use opendal::raw::GlobPattern;

pub(crate) const GLOB_WILDCARDS: [u8; 4] = *b"*?[{";

fn first_wildcard(pattern: &str) -> Option<usize> {
    let mut escaped = false;
    pattern.bytes().position(|byte| {
        let wildcard = !escaped && GLOB_WILDCARDS.contains(&byte);
        escaped = !escaped && byte == b'\\';
        wildcard
    })
}

pub(crate) fn has_glob(pattern: &str) -> bool {
    first_wildcard(pattern).is_some()
}

/// Percent-decode `encoded_path` with a `\` before each decoded ASCII character,
/// so that the glob reads it as a literal.
pub(crate) fn glob_pattern(encoded_path: &str) -> String {
    let mut pieces = encoded_path.split('%');
    let mut pattern = pieces.next().unwrap_or_default().as_bytes().to_vec();
    for piece in pieces {
        let piece = piece.as_bytes();
        let decoded = piece
            .get(..2)
            .filter(|hex| hex.iter().all(u8::is_ascii_hexdigit))
            .and_then(|hex| u8::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok());
        match decoded {
            Some(byte) => {
                if byte.is_ascii() {
                    pattern.push(b'\\');
                }
                pattern.push(byte);
                pattern.extend_from_slice(&piece[2..]);
            }
            None => {
                pattern.push(b'%');
                pattern.extend_from_slice(piece);
            }
        }
    }
    String::from_utf8(pattern).expect("the decoded path is valid UTF-8")
}

fn unescape(pattern: &str) -> String {
    let mut chars = pattern.chars();
    let mut literal = String::with_capacity(pattern.len());
    while let Some(ch) = chars.next() {
        literal.push(match ch {
            '\\' => chars.next().unwrap_or(ch),
            _ => ch,
        });
    }
    literal
}

pub(crate) fn split_glob(pattern: &str) -> Result<Option<(String, &str)>, String> {
    let Some(wildcard) = first_wildcard(pattern) else {
        return Ok(None);
    };
    let root = pattern[..wildcard].rfind('/').map_or(0, |slash| slash + 1);
    let (root, glob) = pattern.split_at(root);
    GlobPattern::new(glob).map_err(|error| format!("invalid glob pattern: {}", error.message()))?;
    Ok(Some((unescape(root), glob)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_glob_at_last_slash_before_first_wildcard() {
        let split = |pattern| {
            split_glob(pattern)
                .unwrap()
                .map(|(root, glob)| (root, glob.to_owned()))
        };
        let parts = |root: &str, glob: &str| Some((root.to_owned(), glob.to_owned()));
        assert_eq!(split("a/b/[0-9]*/c"), parts("a/b/", "[0-9]*/c"));
        assert_eq!(split("a/{x,y}/c"), parts("a/", "{x,y}/c"));
        assert_eq!(split("*.parquet"), parts("", "*.parquet"));
        assert_eq!(
            split(r"r\[1\]/*/\*.parquet"),
            parts("r[1]/", r"*/\*.parquet")
        );
        assert_eq!(split(r"a/r\[1\].parquet"), None);
        assert_eq!(
            split_glob("a/**.parquet"),
            Err("invalid glob pattern: `**` must occupy a whole glob path component".to_owned())
        );
    }

    #[test]
    fn escapes_each_decoded_ascii_character() {
        assert_eq!(
            glob_pattern("r%5B1%5D/*%2A%5c%41%C3%A9.parquet"),
            r"r\[1\]/*\*\\\Aé.parquet"
        );
        assert_eq!(glob_pattern("a%zz%2"), "a%zz%2");
    }
}
