//! mDNS through Windows' own DNS-SD service (Windows 10 and later).
//!
//! Libraries that do this themselves wait for sockets in a way that crashes the whole program
//! when a VPN such as Astrill has hooked Windows networking. The system service is not affected.

use std::collections::HashMap;
use std::ffi::c_void;
use std::io::{Error, Result};
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use windows::Win32::NetworkManagement::Dns::*;
use windows::Win32::System::SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW};
use windows_core::{HSTRING, PCWSTR, PWSTR};

use super::{Event, SERVICE};

const PENDING: u32 = 9506; // DNS_REQUEST_PENDING

enum Signal {
    Registered(u32),
    Announced(String),
    Gone(String),
    Resolved {
        name: String,
        host: String,
        ip: Option<Ipv4Addr>,
        port: u16,
    },
}

/// Who gets each callback's news. Windows may still call back after a cancel, so callbacks get
/// a number to look up here, never a pointer that might be gone.
static WAITING: Mutex<Option<HashMap<usize, Sender<Signal>>>> = Mutex::new(None);
static NEXT: AtomicUsize = AtomicUsize::new(1);

struct Mailbox {
    id: usize,
    signals: Receiver<Signal>,
}

impl Mailbox {
    fn new() -> Self {
        let id = NEXT.fetch_add(1, Relaxed);
        let (sender, signals) = channel();
        let mut waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.get_or_insert_default().insert(id, sender);
        Self { id, signals }
    }

    fn context(&self) -> *mut c_void {
        std::ptr::without_provenance_mut(self.id)
    }
}

impl Drop for Mailbox {
    fn drop(&mut self) {
        let mut waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.get_or_insert_default().remove(&self.id);
    }
}

fn post(context: *const c_void, signal: Signal) {
    let waiting = WAITING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(sender) = waiting.as_ref().and_then(|w| w.get(&context.addr())) {
        let _ = sender.send(signal);
    }
}

fn check(status: u32) -> Result<()> {
    match status {
        0 | PENDING => Ok(()),
        code => Err(Error::from_raw_os_error(code as i32)),
    }
}

/// # Safety
/// `text` is null or a valid string ending in zero.
unsafe fn read(text: PWSTR) -> String {
    if text.is_null() {
        return String::new();
    }
    String::from_utf16_lossy(unsafe { text.as_wide() })
}

unsafe extern "system" fn registered(
    status: u32,
    context: *const c_void,
    instance: *const DNS_SERVICE_INSTANCE,
) {
    if !instance.is_null() {
        unsafe { DnsServiceFreeInstance(instance) };
    }
    post(context, Signal::Registered(status));
}

unsafe extern "system" fn browsed(
    status: u32,
    context: *const c_void,
    records: *const DNS_RECORDW,
) {
    let mut record = records;
    while status == 0 && !record.is_null() {
        let r = unsafe { &*record };
        if r.wType == DNS_TYPE_PTR.0 {
            let name = unsafe { read(r.Data.PTR.pNameHost) };
            let gone = r.dwTtl == 0;
            post(
                context,
                if gone {
                    Signal::Gone(name)
                } else {
                    Signal::Announced(name)
                },
            );
        }
        record = r.pNext;
    }
    if !records.is_null() {
        unsafe { DnsFree(Some(records.cast()), DnsFreeRecordList) };
    }
}

unsafe extern "system" fn resolved(
    status: u32,
    context: *const c_void,
    instance: *const DNS_SERVICE_INSTANCE,
) {
    if instance.is_null() {
        return;
    }
    if status == 0 {
        let i = unsafe { &*instance };
        let name = unsafe { read(i.pszInstanceName) };
        // In network order, so its bytes are already as written.
        let ip = unsafe { i.ip4Address.as_ref() }.map(|ip| Ipv4Addr::from(ip.to_ne_bytes()));
        let (host, port) = (unsafe { read(i.pszHostName) }, i.wPort);
        let news = Signal::Resolved {
            name,
            host,
            ip,
            port,
        };
        post(context, news);
    }
    unsafe { DnsServiceFreeInstance(instance) };
}

pub struct Announcement {
    mailbox: Mailbox,
    instance: *mut DNS_SERVICE_INSTANCE,
}

impl Announcement {
    pub fn new(name: &str, port: u16) -> Result<Self> {
        let mut host = [0; 256];
        let mut length = host.len() as u32;
        let text = Some(PWSTR(host.as_mut_ptr()));
        unsafe { GetComputerNameExW(ComputerNameDnsHostname, text, &mut length)? };
        let host = String::from_utf16_lossy(&host[..length as usize]);
        let (name, host) = (
            HSTRING::from(format!("{name}.{SERVICE}")),
            HSTRING::from(format!("{host}.local")),
        );
        let (key, value) = (HSTRING::from("v"), HSTRING::from("1"));
        let (keys, values) = ([PCWSTR(key.as_ptr())], [PCWSTR(value.as_ptr())]);
        // Without an address: Windows fills in the right one for each network.
        let instance = unsafe {
            DnsServiceConstructInstance(
                &name,
                &host,
                None,
                None,
                port,
                0,
                0,
                1,
                keys.as_ptr(),
                values.as_ptr(),
            )
        };
        if instance.is_null() {
            return Err(Error::last_os_error());
        }
        let this = Self {
            mailbox: Mailbox::new(),
            instance,
        };
        check(unsafe { DnsServiceRegister(&this.request(), None) })?;
        // Checking that the name is free takes about a second.
        match this.mailbox.signals.recv_timeout(Duration::from_secs(5)) {
            Ok(Signal::Registered(status)) => check(status)?,
            _ => return Err(std::io::ErrorKind::TimedOut.into()),
        }
        Ok(this)
    }

    fn request(&self) -> DNS_SERVICE_REGISTER_REQUEST {
        DNS_SERVICE_REGISTER_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1.0,
            pServiceInstance: self.instance,
            pRegisterCompletionCallback: Some(registered),
            pQueryContext: self.mailbox.context(),
            ..Default::default()
        }
    }
}

impl Drop for Announcement {
    fn drop(&mut self) {
        unsafe {
            // Says goodbye, or others would keep listing this computer for a while.
            if check(DnsServiceDeRegister(&self.request(), None)).is_ok() {
                let _ = self.mailbox.signals.recv_timeout(Duration::from_secs(2));
            }
            DnsServiceFreeInstance(self.instance);
        }
    }
}

pub struct Search {
    mailbox: Mailbox,
    cancel: DNS_SERVICE_CANCEL,
}

impl Search {
    pub fn new() -> Result<Self> {
        let mut this = Self {
            mailbox: Mailbox::new(),
            cancel: DNS_SERVICE_CANCEL::default(),
        };
        let service = HSTRING::from(SERVICE);
        let request = DNS_SERVICE_BROWSE_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1.0,
            InterfaceIndex: 0,
            QueryName: PCWSTR(service.as_ptr()),
            Anonymous: DNS_SERVICE_BROWSE_REQUEST_0 {
                pBrowseCallback: Some(browsed),
            },
            pQueryContext: this.mailbox.context(),
        };
        check(unsafe { DnsServiceBrowse(&request, &mut this.cancel) } as u32)?;
        Ok(this)
    }

    pub fn next(&self, patience: Duration) -> Option<Event> {
        match self.mailbox.signals.recv_timeout(patience).ok()? {
            Signal::Announced(name) => {
                self.resolve(&name);
                None
            }
            Signal::Gone(name) => Some(Event::Gone(name)),
            Signal::Resolved {
                name,
                host,
                ip,
                port,
            } => {
                // Windows gives only one address, which can be that of a VPN. Ask for the rest.
                let all = (host.as_str(), port)
                    .to_socket_addrs()
                    .into_iter()
                    .flatten();
                let mut addresses: Vec<_> = all
                    .filter_map(|a| match a {
                        SocketAddr::V4(a) => Some(*a.ip()),
                        SocketAddr::V6(_) => None,
                    })
                    .collect();
                addresses.extend(ip);
                Some(Event::Here(name, addresses, port))
            }
            Signal::Registered(_) => None,
        }
    }

    /// The answer arrives as `Signal::Resolved`, or never.
    fn resolve(&self, name: &str) {
        let name = HSTRING::from(name);
        let request = DNS_SERVICE_RESOLVE_REQUEST {
            Version: DNS_QUERY_REQUEST_VERSION1.0,
            InterfaceIndex: 0,
            QueryName: PWSTR(name.as_ptr().cast_mut()),
            pResolveCompletionCallback: Some(resolved),
            pQueryContext: self.mailbox.context(),
        };
        let mut cancel = DNS_SERVICE_CANCEL::default();
        let _ = unsafe { DnsServiceResolve(&request, &mut cancel) };
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        let _ = unsafe { DnsServiceBrowseCancel(&self.cancel) };
    }
}
