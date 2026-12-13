// SPDX-License-Identifier: Apache-2.0
//! Pure parsers for the host facts on Linux (the files glibc reads). They are pure so that macOS tests them too.
#![cfg_attr(target_os = "macos", allow(dead_code))]

/// `/proc/loadavg` ("0.52 0.58 0.59 1/389 12345") -> the three load averages, as glibc `getloadavg` reads them.
pub(crate) fn parse_loadavg(text: &str) -> Option<[f64; 3]> {
    let mut words = text.split_ascii_whitespace().map(|w| w.parse::<f64>().ok());
    let one = words.next()??;
    let five = words.next()??;
    let fifteen = words.next()??;
    Some([one, five, fifteen])
}

/// `/sys/devices/system/cpu/online` ("0-3,5,7-9") -> the number of online CPUs, or `None` when malformed or zero.
pub(crate) fn parse_cpu_list(text: &str) -> Option<u64> {
    let mut total: u64 = 0;
    for part in text.trim().split(',') {
        let part = part.trim();
        let count = match part.split_once('-') {
            Some((a, b)) => {
                let (a, b) = (a.parse::<u64>().ok()?, b.parse::<u64>().ok()?);
                b.checked_sub(a)?.checked_add(1)?
            }
            None => {
                part.parse::<u64>().ok()?;
                1
            }
        };
        total = total.checked_add(count)?;
    }
    (total > 0).then_some(total)
}

/// The `cpuN` lines of `/proc/stat` (glibc's fallback count), or `None` when there are none.
pub(crate) fn count_stat_cpus(text: &str) -> Option<u64> {
    let n = text
        .lines()
        .filter(|l| {
            l.strip_prefix("cpu")
                .and_then(|rest| {
                    rest.split_ascii_whitespace()
                        .next()
                        .filter(|n| rest.starts_with(n))
                })
                .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .count();
    u64::try_from(n).ok().filter(|n| *n > 0)
}

/// `AT_PAGESZ` (6) in `/proc/self/auxv` bytes: native-endian (type, value) pairs of the pointer width.
pub(crate) fn parse_auxv_page_size(raw: &[u8]) -> Option<u64> {
    const AT_NULL: u64 = 0;
    const AT_PAGESZ: u64 = 6;
    let width = std::mem::size_of::<usize>();
    let word = |chunk: &[u8]| -> Option<u64> {
        let bytes: [u8; std::mem::size_of::<usize>()] = chunk.try_into().ok()?;
        u64::try_from(usize::from_ne_bytes(bytes)).ok()
    };
    let mut pairs = raw.chunks_exact(width.checked_mul(2)?);
    for pair in pairs.by_ref() {
        let (key, value) = pair.split_at(width);
        match word(key)? {
            AT_NULL => return None,
            AT_PAGESZ => return word(value).filter(|v| *v > 0),
            _ => {}
        }
    }
    None
}
