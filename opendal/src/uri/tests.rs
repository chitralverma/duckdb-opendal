use super::*;

fn resolved(url: &str) -> Resolved {
    opendal::init_default_registry();
    let url = CString::new(url).unwrap();
    match unsafe { resolve(url.as_ptr(), true) } {
        Ok(parts) => parts,
        Err((_, message)) => panic!("resolve failed: {message}"),
    }
}

fn parsed(url: &str) -> (String, String, String) {
    let (scheme, authority, path, _) = resolved(url);
    (
        scheme.into_string().unwrap(),
        authority.into_string().unwrap(),
        path.into_string().unwrap(),
    )
}

#[test]
fn resolves_universal_url_shape() {
    assert_eq!(
        parsed("S3://bucket/a//b%20c/"),
        (
            "s3".to_string(),
            "bucket".to_string(),
            "a//b c/".to_string()
        )
    );
    assert_eq!(
        parsed("memory:///a\\b%5Cc"),
        ("memory".to_string(), "".to_string(), "a/b\\c".to_string())
    );
    assert_eq!(
        parsed("memory:///registry/path"),
        (
            "memory".to_string(),
            "".to_string(),
            "registry/path".to_string()
        )
    );
}

#[test]
fn returns_a_pattern_only_for_a_raw_wildcard_in_the_path() {
    let pattern = |url| {
        resolved(url)
            .3
            .map(|pattern| pattern.into_string().unwrap())
    };
    assert_eq!(
        pattern("s3://b/r%5B1%5D/*.parquet").as_deref(),
        Some(r"r\[1\]/*.parquet")
    );
    assert_eq!(pattern("s3://b/r%5B1%5D.parquet"), None);
    assert_eq!(pattern("memory://[::1]/a.parquet"), None);
    let url = CString::new("s3://b/*.parquet").unwrap();
    assert!(matches!(
        unsafe { resolve(url.as_ptr(), false) },
        Ok((_, _, _, None))
    ));
}

#[test]
fn rejects_ambiguous_url_features() {
    for url in [
        "s3://bucket/key?version=1",
        "s3://bucket/key#fragment",
        "s3://user@bucket/key",
        "s3://bucket/a%2Fb",
    ] {
        let url = CString::new(url).unwrap();
        assert!(unsafe { resolve(url.as_ptr(), true) }.is_err());
    }
}
