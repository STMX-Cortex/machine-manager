// SPDX-License-Identifier: Apache-2.0
//! The two-call read of a variable-size kernel value (a size query, then the read), with a bounded retry when
//! the value grows between the calls (R2a S3; Python's `sysctl_raw` gives up at once).
#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

use std::io;

/// Attempts of the size query and read before the value counts as unavailable.
pub(crate) const SIZE_RETRIES: usize = 3;

/// `call(None)` asks for the size; `call(Some(buf))` reads into `buf` and returns the bytes written. A read
/// that fails with ENOMEM (the value grew past the queried size) starts again with a fresh size query, at most
/// [`SIZE_RETRIES`] times in all. Any other failure is `None`.
pub(crate) fn read_sized(
    mut call: impl FnMut(Option<&mut [u8]>) -> io::Result<usize>,
) -> Option<Vec<u8>> {
    let enomem = rustix::io::Errno::NOMEM.raw_os_error();
    for _ in 0..SIZE_RETRIES {
        let size = call(None).ok()?;
        // create_string_buffer(size.value): at least one byte, so the pointer is never dangling.
        let mut buf = vec![0u8; size.max(1)];
        match call(Some(buf.get_mut(..size)?)) {
            Ok(got) => {
                buf.truncate(got.min(size));
                return Some(buf);
            }
            Err(e) if e.raw_os_error() == Some(enomem) => continue,
            Err(_) => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn enomem() -> io::Error {
        io::Error::from_raw_os_error(rustix::io::Errno::NOMEM.raw_os_error())
    }

    #[test]
    fn a_growing_value_is_read_again() {
        let mut sizes = vec![4usize, 8].into_iter();
        let mut len = 0;
        let got = read_sized(|buf| match buf {
            None => {
                len = sizes.next().unwrap_or(8);
                Ok(len)
            }
            Some(b) if b.len() < 8 => Err(enomem()),
            Some(b) => {
                b.copy_from_slice(b"abcdefgh");
                Ok(8)
            }
        });
        assert_eq!(got.as_deref(), Some(&b"abcdefgh"[..]));
        let _ = len;
    }

    #[test]
    fn retries_are_bounded_and_other_errors_end_at_once() {
        let mut calls = 0;
        assert_eq!(
            read_sized(|buf| {
                calls += 1;
                match buf {
                    None => Ok(4),
                    Some(_) => Err(enomem()),
                }
            }),
            None
        );
        assert_eq!(calls, 2 * SIZE_RETRIES);
        let mut reads = 0;
        assert_eq!(
            read_sized(|buf| match buf {
                None => Ok(4),
                Some(_) => {
                    reads += 1;
                    Err(io::Error::from_raw_os_error(
                        rustix::io::Errno::PERM.raw_os_error(),
                    ))
                }
            }),
            None
        );
        assert_eq!(reads, 1);
        assert_eq!(
            read_sized(|_| Err(enomem())),
            None,
            "a failed size query ends at once"
        );
        assert_eq!(
            read_sized(|buf| match buf {
                None => Ok(0),
                Some(_) => Ok(0),
            }),
            Some(Vec::new())
        );
    }
}
