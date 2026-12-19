//! The pieces of Python's standard library the renderers used: `fnmatch.fnmatchcase`, `urllib.parse.quote`/`unquote`,
//! the path of `urlparse`, `str.isalnum`.

/// `fnmatch.fnmatchcase(text, pattern)`: `*`, `?`, `[seq]`, `[!seq]`.
pub fn fnmatch(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    matches(&p, &t)
}

enum Class {
    Char(char),
    Range(char, char),
}

/// The class starting at `p[0] == '['`: the closing index, whether it negates and its members; `None` when it is not closed
/// (the `[` is then an ordinary character).
fn class_of(p: &[char]) -> Option<(usize, bool, Vec<Class>)> {
    let n = p.len();
    let mut j = 1;
    if j < n && p[j] == '!' {
        j += 1;
    }
    if j < n && p[j] == ']' {
        j += 1;
    }
    while j < n && p[j] != ']' {
        j += 1;
    }
    if j >= n {
        return None;
    }
    let mut stuff = &p[1..j];
    let negate = stuff.first() == Some(&'!');
    if negate {
        stuff = &stuff[1..];
    }
    let mut members = Vec::new();
    let mut k = 0;
    while k < stuff.len() {
        if k + 2 < stuff.len() && stuff[k + 1] == '-' {
            members.push(Class::Range(stuff[k], stuff[k + 2]));
            k += 3;
        } else {
            members.push(Class::Char(stuff[k]));
            k += 1;
        }
    }
    Some((j, negate, members))
}

fn matches(p: &[char], t: &[char]) -> bool {
    let Some(&c) = p.first() else {
        return t.is_empty();
    };
    match c {
        '*' => {
            let rest = &p[1..];
            (0..=t.len()).any(|i| matches(rest, &t[i..]))
        }
        '?' => !t.is_empty() && matches(&p[1..], &t[1..]),
        '[' => match class_of(p) {
            None => t.first() == Some(&'[') && matches(&p[1..], &t[1..]),
            Some((end, negate, members)) => {
                let Some(&ch) = t.first() else { return false };
                let inside = members.iter().any(|m| match m {
                    Class::Char(x) => *x == ch,
                    Class::Range(a, b) => a <= &ch && &ch <= b,
                });
                inside != negate && matches(&p[end + 1..], &t[1..])
            }
        },
        c => t.first() == Some(&c) && matches(&p[1..], &t[1..]),
    }
}

/// `urllib.parse.quote(text, safe=safe)`: everything but letters, digits, `_.-~` and the `safe` characters is percent-encoded.
pub fn quote(text: &str, safe: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(byte, b'_' | b'.' | b'-' | b'~')
            || safe.as_bytes().contains(&byte)
        {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// `urllib.parse.unquote(text)`: `%XX` sequences decoded as UTF-8 (bad bytes become U+FFFD).
pub fn unquote(text: &str) -> String {
    let bytes = text.as_bytes();
    let hex = |b: u8| (b as char).to_digit(16);
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `urllib.parse.urlparse(url).path`.
pub fn url_path(url: &str) -> String {
    let rest = match url.split_once("://") {
        Some((scheme, after))
            if !scheme.is_empty()
                && scheme
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+-.".contains(c)) =>
        {
            match after.find(['/', '?', '#']) {
                Some(i) => &after[i..],
                None => "",
            }
        }
        _ => match url.strip_prefix("//") {
            Some(after) => match after.find(['/', '?', '#']) {
                Some(i) => &after[i..],
                None => "",
            },
            None => url,
        },
    };
    let end = rest.find(['?', '#']).unwrap_or(rest.len());
    rest[..end].to_owned()
}

/// `str.isalnum()` for a non-empty text.
pub fn is_alnum(text: &str) -> bool {
    !text.is_empty() && text.chars().all(char::is_alphanumeric)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnmatch_is_python_s() {
        assert!(fnmatch("example-archive/*", "example-archive/a/b"));
        assert!(fnmatch("*-private-history", "x/y-private-history"));
        assert!(fnmatch("a?c", "abc") && !fnmatch("a?c", "ac"));
        assert!(fnmatch("[ab]x", "bx") && !fnmatch("[ab]x", "cx"));
        assert!(fnmatch("[!ab]x", "cx") && !fnmatch("[!ab]x", "ax"));
        assert!(fnmatch("[a-c]x", "bx") && !fnmatch("[a-c]x", "dx"));
        assert!(fnmatch("[]x", "[]x") && fnmatch("a[", "a["));
        assert!(!fnmatch("abc", "abcd") && fnmatch("*", ""));
    }

    #[test]
    fn quote_and_unquote_round_trip() {
        assert_eq!(quote("o/a b", "/"), "o/a%20b");
        assert_eq!(quote("o/ä", "/"), "o/%C3%A4");
        assert_eq!(unquote("o%2Fa%20b%C3%A4"), "o/a bä");
        assert_eq!(unquote("100%"), "100%");
        assert_eq!(unquote("a%zzb"), "a%zzb");
    }

    #[test]
    fn url_path_is_urlparse() {
        assert_eq!(
            url_path("https://h:3000/api/v1/repos/o/n?x=1#f"),
            "/api/v1/repos/o/n"
        );
        assert_eq!(url_path("/api/v1/repos/o/n"), "/api/v1/repos/o/n");
        assert_eq!(url_path("https://h"), "");
        assert_eq!(url_path("//h/p"), "/p");
    }
}
