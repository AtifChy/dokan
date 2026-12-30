use dokan_core::{DownloadSource, DownloadSourceError};

#[test]
fn parses_request_url_and_decodes_only_the_local_filename() {
    let source = DownloadSource::parse(
        "https://EXAMPLE.com:443/releases/tool%20kit.zip?token=abc%2Fdef#documentation",
    )
    .unwrap();
    assert_eq!(source.filename(), "tool kit.zip");
    assert_eq!(
        source.request_url().as_str(),
        "https://example.com/releases/tool%20kit.zip?token=abc%2Fdef"
    );
}

#[test]
fn rename_fragment_wins_and_is_removed_from_the_request() {
    let source =
        DownloadSource::parse("https://example.com/download?id=42#/tool%20kit.zip").unwrap();
    assert_eq!(source.filename(), "tool kit.zip");
    assert_eq!(
        source.request_url().as_str(),
        "https://example.com/download?id=42"
    );
    assert_eq!(
        DownloadSource::parse("https://example.com/#/tool.exe")
            .unwrap()
            .filename(),
        "tool.exe"
    );
    // An invalid explicit name must not silently fall back to the original name.
    for url in [
        "https://example.com/tool.zip#/",
        "https://example.com/tool.zip#/../outside.zip",
    ] {
        assert!(DownloadSource::parse(url).is_err());
    }
}

#[test]
fn ordinary_fragments_and_queries_do_not_choose_a_different_filename() {
    let source =
        DownloadSource::parse("http://example.com/download?file=tool.zip#section").unwrap();
    assert_eq!(source.filename(), "download");
    assert_eq!(
        source.request_url().as_str(),
        "http://example.com/download?file=tool.zip"
    );
    for input in [
        "https://example.com",
        "https://example.com/",
        "https://example.com/releases/#section",
    ] {
        assert!(matches!(
            DownloadSource::parse(input),
            Err(DownloadSourceError::MissingFilename)
        ));
    }
}

#[test]
fn rejects_raw_and_encoded_path_syntax_and_windows_reserved_characters() {
    for name in [
        "../outside.zip",
        "/absolute.exe",
        "C:/drive.exe",
        "C:%5Cdrive.exe",
        "dir%2Ftool.zip",
        "dir%5Ctool.zip",
        "%2e%2e",
        ".",
        "..",
        "a%3Ab.zip",
        "a%3Cb.zip",
        "a%3Eb.zip",
        "a%22b.zip",
        "a%7Cb.zip",
        "a%3Fb.zip",
        "a%2Ab.zip",
        "a.zip%3Astream",
        "a.zip.",
        "a.zip%20",
    ] {
        let input = format!("https://example.com/download#/{name}");
        assert!(DownloadSource::parse(&input).is_err(), "accepted {name}");
    }
    assert!(DownloadSource::parse("https://example.com/a%2Fb.zip").is_err());
    assert!(DownloadSource::parse("https://example.com/a%5Cb.zip").is_err());
}

#[test]
fn rejects_windows_device_names_with_case_extensions_and_spaces() {
    for name in [
        "CON",
        "con.exe",
        "PRN.zip",
        "aux",
        "nul.tar.gz",
        "NUL .txt",
        "COM1.zip",
        "com9",
        "LPT1.exe",
        "lpt9.zip",
        "conin$",
        "CONOUT$.exe",
        "COM%C2%B9.txt",
    ] {
        let input = format!("https://example.com/download#/{name}");
        assert!(DownloadSource::parse(&input).is_err(), "accepted {name}");
    }
    for name in [
        "COM0.zip",
        "COM10.zip",
        "lpt0.txt",
        "console.exe",
        ".hidden",
        "a+b=%25.zip",
    ] {
        assert!(DownloadSource::parse(&format!("https://example.com/download#/{name}")).is_ok());
    }
}

#[test]
fn rejects_controls_and_does_not_silently_repair_raw_url_input() {
    for name in ["a%00.zip", "a%01.zip", "a%1F.zip", "a%7F.zip"] {
        assert!(DownloadSource::parse(&format!("https://example.com/{name}")).is_err());
    }
    for input in [
        " https://example.com/a.zip",
        "https://example.com/a.zip ",
        "https://example.com/a\n.zip",
        "https://example.com/a\t.zip",
        "https://example.com/dir\\a.zip",
    ] {
        assert!(matches!(
            DownloadSource::parse(input),
            Err(DownloadSourceError::InvalidUrlCharacters)
        ));
    }
}

#[test]
fn supports_one_ascii_filename_up_to_255_bytes() {
    assert_eq!(
        DownloadSource::parse(&format!("https://example.com/#/{}", "a".repeat(255)))
            .unwrap()
            .filename()
            .len(),
        255
    );
    assert_eq!(
        DownloadSource::parse(&format!("https://example.com/#/{}", "%61".repeat(255)))
            .unwrap()
            .filename()
            .len(),
        255
    );
    for name in ["a".repeat(256), "%61".repeat(256), "a".repeat(1_000_000)] {
        assert!(matches!(
            DownloadSource::parse(&format!("https://example.com/#/{name}")),
            Err(DownloadSourceError::InvalidFilename { .. })
        ));
    }
}

#[test]
fn unicode_filenames_are_validated_and_distinguished_from_invalid_utf8_and_controls() {
    assert!(matches!(
        DownloadSource::parse("https://example.com/%FF.zip"),
        Err(DownloadSourceError::InvalidFilenameEncoding(_))
    ));
    assert_eq!(
        DownloadSource::parse("https://example.com/caf%C3%A9.zip")
            .unwrap()
            .filename(),
        "café.zip"
    );
    assert_eq!(
        DownloadSource::parse("https://example.com/#/工具.zip")
            .unwrap()
            .filename(),
        "工具.zip"
    );
    for input in [
        "https://example.com/%C2%80.zip",
        "https://example.com/COM%C2%B9.txt",
        &format!("https://example.com/#/{}.zip", "工".repeat(85)),
    ] {
        assert!(
            matches!(
                DownloadSource::parse(input),
                Err(DownloadSourceError::InvalidFilename { .. })
            ),
            "accepted {input}"
        );
    }
    let source = DownloadSource::parse("https://bücher.example/工具.zip#/tool.zip").unwrap();
    assert_eq!(
        source.request_url().host_str(),
        Some("xn--bcher-kva.example")
    );
    assert_eq!(source.filename(), "tool.zip");
}

#[test]
fn percent_decoding_happens_once_and_plus_is_not_a_space() {
    let source = DownloadSource::parse("https://example.com/%252e%252e%252ftool+kit.zip").unwrap();
    assert_eq!(source.filename(), "%2e%2e%2ftool+kit.zip");
    assert_eq!(source.request_url().path(), "/%252e%252e%252ftool+kit.zip");
    assert_eq!(
        DownloadSource::parse("https://example.com/a%ZZ.zip")
            .unwrap()
            .filename(),
        "a%ZZ.zip"
    );
}

#[test]
fn unsupported_schemes_credentials_and_relative_urls_fail_explicitly() {
    for input in [
        "ftp://example.com/a.zip",
        "file:///C:/a.zip",
        "data:text/plain,abc",
    ] {
        assert!(matches!(
            DownloadSource::parse(input),
            Err(DownloadSourceError::UnsupportedScheme { .. })
        ));
    }
    for input in [
        "https://user:secret@example.com/a.zip",
        "https://user@example.com/a.zip",
    ] {
        assert!(matches!(
            DownloadSource::parse(input),
            Err(DownloadSourceError::CredentialsNotSupported)
        ));
    }
    for input in ["a.zip", "/a.zip", "https://[:::1]/a.zip", "https://"] {
        assert!(matches!(
            DownloadSource::parse(input),
            Err(DownloadSourceError::InvalidUrl(_))
        ));
    }
}

#[test]
fn serialized_source_contains_the_request_target_and_validated_filename() {
    let source = DownloadSource::parse("https://example.com/get?x=1#/a.zip").unwrap();
    let value = serde_json::to_value(&source).unwrap();
    assert_eq!(value["request_url"], "https://example.com/get?x=1");
    assert_eq!(value["filename"], "a.zip");
}
