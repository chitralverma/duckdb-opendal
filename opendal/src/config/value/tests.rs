use super::*;

#[test]
fn parses_raw_and_human_units() {
    assert_eq!(
        ByteSize::parse("io", "chunk_size", "1048576")
            .unwrap()
            .get(),
        1_048_576
    );
    assert_eq!(
        ByteSize::parse("io", "chunk_size", "1 MiB").unwrap().get(),
        1_048_576
    );
    assert_eq!(
        ByteSize::parse("io", "chunk_size", "256 KiB")
            .unwrap()
            .get(),
        262_144
    );
    assert_eq!(
        ByteSize::parse("io", "chunk_size", "1 MB").unwrap().get(),
        1_000_000
    );
    assert_eq!(
        ByteSize::parse("io", "chunk_size", "8 Mb").unwrap().get(),
        1_000_000
    );
    assert_eq!(
        ByteSize::parse("io", "chunk_size", "8 Mib").unwrap().get(),
        1_048_576
    );
    assert!(ByteSize::parse("io", "chunk_size", "1 b").is_err());
    for (value, bytes) in [
        ("2 KB", 2_000),
        ("2 kB", 2_000),
        ("16 kb", 2_000),
        ("3 GB", 3_000_000_000),
    ] {
        assert_eq!(
            ByteSize::parse("io", "chunk_size", value).unwrap().get(),
            bytes,
            "{value}"
        );
    }
    for value in ["1 mB", "1 Kb", "1 MIB", "99999999999 EB"] {
        assert!(
            ByteSize::parse("io", "chunk_size", value).is_err(),
            "{value}"
        );
    }

    assert_eq!(
        HumanDuration::parse("timeout", "io_timeout", "15")
            .unwrap()
            .get(),
        Duration::from_secs(15)
    );
    assert_eq!(
        HumanDuration::parse("timeout", "io_timeout", "500ms")
            .unwrap()
            .get(),
        Duration::from_millis(500)
    );
    assert_eq!(
        HumanDuration::parse("timeout", "operation_timeout", "2m")
            .unwrap()
            .get(),
        Duration::from_secs(120)
    );
}

#[test]
fn formats_sizes_exactly() {
    for (bytes, text) in [
        (0, "0 B"),
        (1000, "1000 B"),
        (iec(256, Prefix::Kibi), "256 KiB"),
        (iec(8, Prefix::Mebi), "8 MiB"),
        (3_000_000_000, "3000000000 B"),
    ] {
        assert_eq!(ByteSize::from_bytes(bytes).to_string(), text);
    }
}
