//! Fetching over HTTPS with WinHTTP: it follows the system's proxy and certificates, and Aria
//! needs no network library of its own. Never follows a redirect from HTTPS to HTTP.

use std::ffi::c_void;
use std::io::{Error, ErrorKind, Result};
use std::ptr::{null, null_mut};

use windows::Win32::Networking::WinHttp::*;
use windows_core::{HSTRING, PCWSTR, w};

struct Handle(*mut c_void);

impl Handle {
    fn new(raw: *mut c_void) -> Result<Self> {
        match raw.is_null() {
            true => Err(Error::last_os_error()),
            false => Ok(Self(raw)),
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

fn number(request: &Handle, what: u32) -> Option<u32> {
    let (mut value, mut size) = (0u32, 4u32);
    let what = what | WINHTTP_QUERY_FLAG_NUMBER;
    let into = Some((&raw mut value).cast());
    let result = unsafe {
        WinHttpQueryHeaders(request.0, what, PCWSTR::null(), into, &mut size, null_mut())
    };
    result.ok().map(|()| value)
}

/// Hands over the content in pieces, together with its whole length (0 if unknown).
/// `ErrorKind::NotFound` means that the server answered, but has no such file.
pub fn get(
    url: &str,
    limit: usize,
    mut each: impl FnMut(&[u8], usize) -> Result<()>,
) -> Result<()> {
    let bad = || Error::from(ErrorKind::InvalidInput);
    let (secure, rest) = match url.strip_prefix("https://") {
        Some(rest) => (true, rest),
        None if cfg!(feature = "test-source") => {
            (false, url.strip_prefix("http://").ok_or_else(bad)?)
        }
        None => return Err(bad()),
    };
    let (host, path) = rest.split_once('/').ok_or_else(bad)?;
    let (host, port) = match host.split_once(':') {
        Some((host, port)) => (host, port.parse().map_err(|_| bad())?),
        None => (host, if secure { 443 } else { 80 }),
    };
    let (host, path) = (HSTRING::from(host), HSTRING::from(format!("/{path}")));
    let flags = if secure {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let none = PCWSTR::null();
    unsafe {
        let proxy = WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY;
        let session = Handle::new(WinHttpOpen(w!("Aria"), proxy, none, none, 0))?;
        WinHttpSetTimeouts(session.0, 10_000, 10_000, 10_000, 20_000)?;
        let server = Handle::new(WinHttpConnect(session.0, &host, port, 0))?;
        let request = Handle::new(WinHttpOpenRequest(
            server.0,
            w!("GET"),
            &path,
            none,
            none,
            null(),
            flags,
        ))?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(request.0, null_mut())?;
        match number(&request, WINHTTP_QUERY_STATUS_CODE) {
            Some(200) => {}
            Some(404) => return Err(ErrorKind::NotFound.into()),
            status => return Err(Error::other(format!("status {status:?}"))),
        }
        let whole = number(&request, WINHTTP_QUERY_CONTENT_LENGTH).unwrap_or(0) as usize;
        let (mut buffer, mut total) = (vec![0u8; 64 * 1024], 0);
        loop {
            let mut n = 0;
            WinHttpReadData(
                request.0,
                buffer.as_mut_ptr().cast(),
                buffer.len() as u32,
                &mut n,
            )?;
            total += n as usize;
            if total > limit || whole > limit {
                return Err(ErrorKind::FileTooLarge.into());
            }
            if n == 0 {
                // A connection that breaks off must not look like the end.
                return match whole == 0 || total == whole {
                    true => Ok(()),
                    false => Err(ErrorKind::UnexpectedEof.into()),
                };
            }
            each(&buffer[..n as usize], whole)?;
        }
    }
}
