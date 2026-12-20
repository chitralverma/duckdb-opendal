use super::{copy_options, strip_base, OdCopyOptions};

#[test]
fn strips_the_normalized_base() {
    for base in ["a/b/", "a//b/", "/a/b/", "./a/b/"] {
        assert_eq!(strip_base(base, "a/b/c/d.parquet"), "c/d.parquet");
    }
    assert_eq!(strip_base("", "a/b.parquet"), "a/b.parquet");
}

#[test]
fn accepts_zero_content_length_hint() {
    let options = copy_options(OdCopyOptions {
        if_not_exists: 0,
        if_match: std::ptr::null(),
        if_none_match: std::ptr::null(),
        if_version_match: std::ptr::null(),
        if_version_not_match: std::ptr::null(),
        source_version: std::ptr::null(),
        source_content_length_hint: 0,
        has_source_content_length_hint: 1,
        concurrent: 0,
        has_concurrent: 0,
        chunk_size: 0,
        has_chunk_size: 0,
    })
    .unwrap();
    assert_eq!(options.source_content_length_hint, Some(0));
}
