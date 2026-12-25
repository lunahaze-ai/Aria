//! One copy of Aria at a time may share.

use std::error::Error;
use std::fs::File;

/// Listening and sharing in two separate programs would send the received sound back out, so
/// only one of them may run. `sharing`: whether this is the one that shares.
pub fn claim(sharing: bool) -> Result<File, Box<dyn Error>> {
    let file = File::create(std::env::temp_dir().join("aria-role.lock"))?;
    let (result, other) = if sharing {
        (file.try_lock(), "listening or sharing")
    } else {
        (file.try_lock_shared(), "sharing its sound")
    };
    result.map_err(|_| {
        format!("this computer is already {other}. Stop that first, or the sound would echo")
    })?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listening_and_sharing_exclude_each_other() {
        let Ok(first) = claim(false) else {
            return; // the user is sharing right now
        };
        let second = claim(false).expect("two may listen, for tests");
        assert!(claim(true).is_err());
        drop((first, second));
    }
}
