//! `file:` URIs to and from paths.
//!
//! Servers spell the same file differently (`file:///c%3A/x` and `file:///C:/x` on
//! Windows), so URIs that come back are always turned into paths before comparing,
//! never compared as strings. A URI that is not a plain local file is refused.

use std::path::{Path, PathBuf};

/// The `file:` URI for an absolute path. `None` for relative paths (and, on Unix,
/// names that are not valid UTF-8 are still encoded byte by byte).
pub fn from_path(path: &Path) -> Option<String> {
    if !path.is_absolute() {
        return None;
    }
    let mut out = String::from("file://");
    #[cfg(windows)]
    {
        let s = path.to_str()?;
        let s = s.replace('\\', "/");
        if let Some(unc) = s.strip_prefix("//") {
            // \\server\share\dir -> file://server/share/dir
            let (host, rest) = unc.split_once('/')?;
            if host.is_empty() || host == "?" || host == "." {
                return None;
            }
            encode_into(&mut out, host.as_bytes(), false);
            out.push('/');
            encode_into(&mut out, rest.as_bytes(), true);
        } else {
            out.push('/');
            let bytes = s.as_bytes();
            if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
                out.push(bytes[0].to_ascii_uppercase() as char);
                out.push(':');
                encode_into(&mut out, &bytes[2..], true);
            } else {
                return None;
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        encode_into(&mut out, path.as_os_str().as_bytes(), true);
    }
    Some(out)
}

/// The path a `file:` URI names, or `None` for other schemes, remote hosts (except
/// Windows network shares), and malformed escapes.
pub fn to_path(uri: &str) -> Option<PathBuf> {
    let (scheme, rest) = uri.split_once(':')?;
    if !scheme.eq_ignore_ascii_case("file") {
        return None;
    }
    let rest = rest.strip_prefix("//")?;
    // Query and fragment mean nothing for a file; a literal '?' or '#' in a name is
    // always escaped.
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let (host, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let path = decode(path)?;
    if path.contains(&0) {
        return None;
    }
    let local = host.is_empty() || host.eq_ignore_ascii_case("localhost");
    #[cfg(windows)]
    {
        let path = String::from_utf8(path).ok()?;
        if !local {
            let host = String::from_utf8(decode(host)?).ok()?;
            if host.contains(['/', '\\', '?']) {
                return None;
            }
            return Some(PathBuf::from(format!(
                r"\\{host}{}",
                path.replace('/', "\\")
            )));
        }
        // "/c:/dir" -> "C:\dir"
        let bytes = path.as_bytes();
        if bytes.len() >= 3
            && bytes[0] == b'/'
            && bytes[1].is_ascii_alphabetic()
            && bytes[2] == b':'
        {
            let drive = (bytes[1] as char).to_ascii_uppercase();
            let mut out = format!("{drive}:{}", &path[3..]).replace('/', "\\");
            if out.len() == 2 {
                out.push('\\');
            }
            return Some(PathBuf::from(out));
        }
        None
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        if !local {
            return None;
        }
        Some(PathBuf::from(std::ffi::OsString::from_vec(path)))
    }
}

/// Characters left as they are in a path: unreserved ones, the separator, and the
/// sub-delimiters servers leave unescaped (so URIs look like the ones they produce).
fn keep(b: u8, in_path: bool) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'-' | b'.' | b'_' | b'~' | b'!' | b'$' | b'&' | b'\'' | b'(' | b')'
        )
        || matches!(b, b'*' | b'+' | b',' | b';' | b'=' | b'@')
        || (in_path && b == b'/')
}

fn encode_into(out: &mut String, bytes: &[u8], in_path: bool) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for &b in bytes {
        if keep(b, in_path) {
            out.push(b as char);
        } else {
            out.push('%');
            out.push(HEX[(b >> 4) as usize] as char);
            out.push(HEX[(b & 15) as usize] as char);
        }
    }
}

/// Decodes `%XX` escapes; `None` if one is malformed.
pub fn decode(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = |b: u8| (b as char).to_digit(16);
            let hi = hex(*bytes.get(i + 1)?)?;
            let lo = hex(*bytes.get(i + 2)?)?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn windows_paths_round_trip() {
        for p in [
            r"C:\work\a.rs",
            r"C:\work dir\naïve #1%.rs",
            r"D:\",
            r"\\server\share\dir\x.rs",
        ] {
            let uri = from_path(Path::new(p)).unwrap();
            assert_eq!(to_path(&uri).unwrap(), PathBuf::from(p), "{uri}");
        }
        assert_eq!(
            from_path(Path::new(r"c:\a b\x.rs")).unwrap(),
            "file:///C:/a%20b/x.rs"
        );
    }

    #[cfg(windows)]
    #[test]
    fn the_spellings_servers_use_all_name_the_same_file() {
        let want = PathBuf::from(r"C:\work\a.rs");
        for uri in [
            "file:///c%3A/work/a.rs",
            "file:///C:/work/a.rs",
            "FILE:///c:/work/a.rs",
            "file://localhost/C:/work/a.rs",
            "file:///C:/work/a.rs#L3",
        ] {
            assert_eq!(to_path(uri).as_ref(), Some(&want), "{uri}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn unix_paths_round_trip() {
        for p in ["/home/a/x.rs", "/tmp/a b/naïve #1%.rs", "/"] {
            let uri = from_path(Path::new(p)).unwrap();
            assert_eq!(to_path(&uri).unwrap(), PathBuf::from(p), "{uri}");
        }
        assert_eq!(from_path(Path::new("/a b")).unwrap(), "file:///a%20b");
        assert_eq!(to_path("file://otherhost/x"), None);
    }

    #[test]
    fn other_uris_are_refused() {
        for uri in [
            "http://example.com/x",
            "untitled:Untitled-1",
            "file:/x",
            "file:///C:/bad%zz",
            "file:///C:/nul%00byte",
            "",
        ] {
            assert_eq!(to_path(uri), None, "{uri}");
        }
        assert_eq!(from_path(Path::new("relative/x.rs")), None);
    }
}
