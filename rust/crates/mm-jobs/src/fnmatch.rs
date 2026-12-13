// SPDX-License-Identifier: Apache-2.0
//! Python `fnmatch.fnmatchcase(name, pat)`: the shell pattern (`*`, `?`, `[seq]`, `[!seq]`) on the whole name,
//! case-sensitive, by code point. The pattern parse follows `fnmatch._translate` of Python 3.14 step by step
//! (the bracket scan, the range chunks, the removal of empty ranges), then matches without a regex.

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Star,
    Any,
    Never,
    Lit(char),
    Class {
        neg: bool,
        lits: Vec<char>,
        ranges: Vec<(char, char)>,
    },
}

fn class_of(chunks: &[Vec<char>]) -> Tok {
    // stuff = '-'.join(chunks): empty never matches; "!" matches any character.
    let empty = chunks.iter().all(Vec::is_empty) && chunks.len() <= 1;
    if empty {
        return Tok::Never;
    }
    if chunks.len() == 1 && chunks.first().is_some_and(|c| c.as_slice() == ['!']) {
        return Tok::Any;
    }
    let mut chunks: Vec<Vec<char>> = chunks.to_vec();
    let mut neg = false;
    if let Some(first) = chunks.first_mut()
        && first.first() == Some(&'!')
    {
        neg = true;
        first.remove(0);
    }
    let mut lits = Vec::new();
    let mut ranges = Vec::new();
    let n = chunks.len();
    for (k, ch) in chunks.iter().enumerate() {
        let mut body: &[char] = ch;
        if k > 0 {
            // the first char of this chunk ends the range that the last char of the previous chunk starts
            if let (Some(lo), Some(hi)) = (
                chunks.get(k.saturating_sub(1)).and_then(|p| p.last()),
                body.first(),
            ) {
                ranges.push((*lo, *hi));
            }
            body = body.get(1..).unwrap_or(&[]);
        }
        if k.saturating_add(1) < n {
            body = body.get(..body.len().saturating_sub(1)).unwrap_or(&[]);
        }
        lits.extend_from_slice(body);
    }
    Tok::Class { neg, lits, ranges }
}

fn parse(pat: &str) -> Vec<Tok> {
    let p: Vec<char> = pat.chars().collect();
    let n = p.len();
    let at = |k: usize| p.get(k).copied();
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < n {
        let Some(c) = at(i) else { break };
        i = i.saturating_add(1);
        match c {
            '*' => {
                out.push(Tok::Star);
                while at(i) == Some('*') {
                    i = i.saturating_add(1);
                }
            }
            '?' => out.push(Tok::Any),
            '[' => {
                let mut j = i;
                if at(j) == Some('!') {
                    j = j.saturating_add(1);
                }
                if at(j) == Some(']') {
                    j = j.saturating_add(1);
                }
                while j < n && at(j) != Some(']') {
                    j = j.saturating_add(1);
                }
                if j >= n {
                    out.push(Tok::Lit('['));
                    continue;
                }
                let stuff: Vec<char> = p.get(i..j).unwrap_or(&[]).to_vec();
                let chunks: Vec<Vec<char>> = if !stuff.contains(&'-') {
                    vec![stuff]
                } else {
                    let mut chunks: Vec<Vec<char>> = Vec::new();
                    let mut k = if at(i) == Some('!') {
                        i.saturating_add(2)
                    } else {
                        i.saturating_add(1)
                    };
                    loop {
                        // pat.find('-', k, j)
                        let found = (k..j).find(|&x| at(x) == Some('-'));
                        let Some(f) = found else { break };
                        chunks.push(p.get(i..f).unwrap_or(&[]).to_vec());
                        i = f.saturating_add(1);
                        k = f.saturating_add(3);
                    }
                    let chunk: Vec<char> = p.get(i..j).unwrap_or(&[]).to_vec();
                    if !chunk.is_empty() {
                        chunks.push(chunk);
                    } else if let Some(last) = chunks.last_mut() {
                        last.push('-');
                    }
                    // Remove empty ranges.
                    let mut k = chunks.len().saturating_sub(1);
                    while k > 0 {
                        let prev_last = chunks
                            .get(k.saturating_sub(1))
                            .and_then(|c| c.last())
                            .copied();
                        let cur_first = chunks.get(k).and_then(|c| c.first()).copied();
                        if let (Some(a), Some(b)) = (prev_last, cur_first)
                            && a > b
                        {
                            let cur = chunks.remove(k);
                            if let Some(prev) = chunks.get_mut(k.saturating_sub(1)) {
                                prev.pop();
                                prev.extend_from_slice(cur.get(1..).unwrap_or(&[]));
                            }
                        }
                        k = k.saturating_sub(1);
                    }
                    chunks
                };
                i = j.saturating_add(1);
                out.push(class_of(&chunks));
            }
            other => out.push(Tok::Lit(other)),
        }
    }
    out
}

fn one(t: &Tok, c: u32) -> bool {
    match t {
        Tok::Any => true,
        Tok::Never | Tok::Star => false,
        Tok::Lit(l) => u32::from(*l) == c,
        Tok::Class { neg, lits, ranges } => {
            let hit = lits.iter().any(|l| u32::from(*l) == c)
                || ranges
                    .iter()
                    .any(|(lo, hi)| u32::from(*lo) <= c && c <= u32::from(*hi));
            hit != *neg
        }
    }
}

/// `fnmatch.fnmatchcase(name, pat)`.
pub fn fnmatchcase(name: &str, pat: &str) -> bool {
    let s: Vec<u32> = name.chars().map(u32::from).collect();
    fnmatchcase_points(&s, pat)
}

/// `fnmatch.fnmatchcase(name, pat)` for a name given as Python's code points (`py::surrogateescape_points`: a
/// file name byte that is not UTF-8 is its lone surrogate U+DC80..U+DCFF, which a pattern range can hold).
pub fn fnmatchcase_points(s: &[u32], pat: &str) -> bool {
    let toks = parse(pat);
    let (mut ti, mut si) = (0usize, 0usize);
    let mut back: Option<(usize, usize)> = None;
    loop {
        match toks.get(ti) {
            Some(Tok::Star) => {
                back = Some((ti, si));
                ti = ti.saturating_add(1);
                continue;
            }
            Some(t) => {
                if let Some(c) = s.get(si)
                    && one(t, *c)
                {
                    ti = ti.saturating_add(1);
                    si = si.saturating_add(1);
                    continue;
                }
            }
            None => {
                if si == s.len() {
                    return true;
                }
            }
        }
        match back {
            Some((bt, bs)) if bs < s.len() => {
                back = Some((bt, bs.saturating_add(1)));
                ti = bt.saturating_add(1);
                si = bs.saturating_add(1);
            }
            _ => return false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fnmatchcase as m;

    #[test]
    fn python_cases() {
        // each expected value from Python 3.14 fnmatch.fnmatchcase
        let cases: &[(&str, &str, bool)] = &[
            ("go-build123", "go-build*", true),
            ("go-build", "go-build*", true),
            ("x", "*", true),
            ("", "*", true),
            ("", "?", false),
            ("ab", "a?", true),
            ("A", "a", false),
            ("12", "[0-9][0-9]", true),
            ("1a", "[0-9][0-9]", false),
            ("a", "[!0-9]", true),
            ("5", "[!0-9]", false),
            ("[", "[", true),
            ("[a", "[a", true),
            ("]", "[]]", true),
            ("!", "[!]", false),
            ("[!]", "[!]", true),
            ("a", "[!]a]", false),
            ("b", "[!]a]", true),
            ("-", "[a-]", true),
            ("-", "[-a]", true),
            ("b", "[z-a]", false),
            ("x", "[!z-a]", true),
            ("-", "[!z-a-c]", false),
            ("b", "[!z-a-c]", true),
            ("c", "[!z-a-c]", false),
            ("\\", "[\\]", true),
            ("a.b", "*.b", true),
            ("ab", "a*b*c", false),
            ("abxbc", "a*b*c", true),
            ("a\nb", "a?b", true),
            ("é", "?", true),
            ("&", "[&&]", true),
        ];
        for (name, pat, want) in cases {
            assert_eq!(m(name, pat), *want, "{name:?} {pat:?}");
        }
    }

    /// Python 3.14: `n = b"0\xff".decode("utf-8", "surrogateescape")`; fnmatchcase on its code points.
    #[test]
    fn surrogate_points_match_as_python() {
        let n = [0x30, 0xDCFF];
        assert!(super::fnmatchcase_points(&n, "0[\u{d7ff}-\u{e000}]"));
        assert!(!super::fnmatchcase_points(&n, "0[\u{200b}]"));
        assert!(super::fnmatchcase_points(&n, "0?"));
        assert!(super::fnmatchcase_points(&n, "0[!a]"));
    }
}
