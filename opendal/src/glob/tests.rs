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
