use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use http::{Request, Response, StatusCode};
use opendal::{Buffer, HttpBody, HttpTransport, HttpTransporter, OperationContext};

use super::*;

struct CapturedRequest {
    url: String,
    auth: Option<String>,
    token: Option<String>,
}

type KeyValue = (&'static str, &'static str);
type MappingCase = (
    &'static str,
    &'static [KeyValue],
    &'static str,
    Option<&'static str>,
);
type RequiredCase = (&'static str, &'static [KeyValue], &'static str);

#[derive(Clone, Default)]
struct CaptureTransport {
    requests: Arc<Mutex<Vec<CapturedRequest>>>,
}

impl HttpTransport for CaptureTransport {
    async fn fetch(&self, req: Request<Buffer>) -> opendal::Result<Response<HttpBody>> {
        let auth = req
            .headers()
            .get(http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let token = req
            .headers()
            .get("x-amz-security-token")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        self.requests.lock().unwrap().push(CapturedRequest {
            url: req.uri().to_string(),
            auth,
            token,
        });
        Ok(Response::builder()
            .status(StatusCode::NOT_FOUND)
            .body(HttpBody::new(futures::stream::empty(), Some(0)))
            .unwrap())
    }
}

fn build(uri: &str, cfg: &[(&str, &str)]) -> Result<Operator, (OdErrorCode, String)> {
    let pairs = cfg
        .iter()
        .map(|&(k, v)| (k.to_owned(), v.to_owned()))
        .collect::<Vec<_>>();
    let parsed = OperatorUri::new(uri, pairs).unwrap();
    build_operator(parsed)
}

fn capture_stat(uri: &str, cfg: &[(&str, &str)]) -> (Operator, CapturedRequest, opendal::Error) {
    let op = build(uri, cfg).unwrap_or_else(|(_, msg)| panic!("{uri} failed: {msg}"));
    let capture = CaptureTransport::default();
    let ctx = OperationContext::new().with_http_transport(HttpTransporter::new(capture.clone()));
    let op = op.with_context(ctx);
    let err = crate::runtime::block_on(op.stat("obj")).unwrap_err();
    let recorded = capture.requests.lock().unwrap().pop().unwrap();
    (op, recorded, err)
}

fn credential_region(auth: Option<&str>) -> Option<String> {
    let auth = auth?;
    let cred = auth.split("Credential=").nth(1)?;
    let scope = cred.split(',').next()?;
    let parts: Vec<_> = scope.split('/').collect();
    parts.get(2).map(|r| (*r).to_owned())
}

#[test]
fn supported_schemes_exclude_supabase_and_keep_expected_s3_providers() {
    let (_, schemes) = supported_schemes();
    assert!(!is_supported("supabase"));
    assert!(!schemes.iter().any(|s| s == "supabase"));

    let (code, message) = build("supabase://bucket", &[]).unwrap_err();
    assert_eq!(code, OdErrorCode::Unsupported);
    assert!(message.contains("supabase"), "{message}");

    for mapping in MAPPINGS {
        assert!(is_supported(mapping.scheme), "missing {}", mapping.scheme);
    }
    #[cfg(feature = "services-s3")]
    assert!(is_supported("s3"));
    #[cfg(feature = "services-r2")]
    assert!(is_supported("r2"));
    #[cfg(feature = "services-oci")]
    assert!(is_supported("oci"));

    #[cfg(feature = "default")]
    assert_eq!(
        schemes.as_slice(),
        &[
            "akamai",
            "azblob",
            "azdls",
            "azfile",
            "exoscale",
            "file",
            "fs",
            "garage",
            "gcs",
            "hetzner",
            "http",
            "https",
            "ibm-cos",
            "idrive-e2",
            "ionos",
            "memory",
            "minio",
            "neon",
            "oci",
            "ovhcloud",
            "qingstor",
            "r2",
            "rustfs",
            "s3",
            "scaleway",
            "seaweedfs",
            "sftp",
            "spaces",
            "tigris",
            "wasabi",
        ]
    );
}

#[cfg(all(
    feature = "services-akamai",
    feature = "services-exoscale",
    feature = "services-garage",
    feature = "services-hetzner",
    feature = "services-ibm-cos",
    feature = "services-idrive-e2",
    feature = "services-ionos",
    feature = "services-minio",
    feature = "services-neon",
    feature = "services-ovhcloud",
    feature = "services-qingstor",
    feature = "services-rustfs",
    feature = "services-scaleway",
    feature = "services-seaweedfs",
    feature = "services-spaces",
    feature = "services-tigris",
    feature = "services-wasabi",
))]
#[test]
fn mapped_schemes_match_endpoints_addressing_and_signing_regions() {
    let creds = [
        ("access_key_id", "ak"),
        ("secret_access_key", "sk"),
        ("disable_config_load", "true"),
    ];
    let cases: &[MappingCase] = &[
        (
            "akamai://mybucket",
            &[("endpoint", "https://us-east-1.linodeobjects.com")],
            "https://mybucket.us-east-1.linodeobjects.com/obj",
            Some("us-east-1"),
        ),
        (
            "exoscale://mybucket",
            &[("zone", "ch-gva-2")],
            "https://sos-ch-gva-2.exo.io/mybucket/obj",
            Some("ch-gva-2"),
        ),
        (
            "garage://mybucket",
            &[("endpoint", "http://127.0.0.1:3900"), ("region", "garage")],
            "http://127.0.0.1:3900/mybucket/obj",
            Some("garage"),
        ),
        (
            "hetzner://mybucket",
            &[("location", "fsn1")],
            "https://mybucket.fsn1.your-objectstorage.com/obj",
            Some("fsn1"),
        ),
        (
            "hetzner://mybucket",
            &[("location", "fsn1"), ("region", "eu-central")],
            "https://mybucket.fsn1.your-objectstorage.com/obj",
            Some("eu-central"),
        ),
        (
            "hetzner://mybucket",
            &[
                ("endpoint", "http://127.0.0.1:9000"),
                ("location", "fsn1"),
                ("enable_virtual_host_style", "false"),
            ],
            "http://127.0.0.1:9000/mybucket/obj",
            Some("fsn1"),
        ),
        (
            "ibm-cos://mybucket",
            &[(
                "endpoint",
                "https://s3.us-south.cloud-object-storage.appdomain.cloud",
            )],
            "https://s3.us-south.cloud-object-storage.appdomain.cloud/mybucket/obj",
            Some("us-standard"),
        ),
        (
            "idrive-e2://mybucket",
            &[("endpoint", "https://e2.example.com")],
            "https://e2.example.com/mybucket/obj",
            Some("us-east-1"),
        ),
        (
            "ionos://mybucket",
            &[("region", "de")],
            "https://s3.eu-central-1.ionoscloud.com/mybucket/obj",
            Some("de"),
        ),
        (
            "minio://mybucket",
            &[("endpoint", "http://127.0.0.1:9000")],
            "http://127.0.0.1:9000/mybucket/obj",
            Some("auto"),
        ),
        (
            "neon://mybucket",
            &[(
                "endpoint",
                "https://br-a.storage.c-6.us-east-2.aws.neon.tech",
            )],
            "https://br-a.storage.c-6.us-east-2.aws.neon.tech/mybucket/obj",
            Some("us-east-2"),
        ),
        (
            "neon://mybucket",
            &[
                ("endpoint", "http://127.0.0.1:9000"),
                ("region", "eu-west-1"),
            ],
            "http://127.0.0.1:9000/mybucket/obj",
            Some("eu-west-1"),
        ),
        (
            "ovhcloud://mybucket",
            &[("region", "gra")],
            "https://mybucket.s3.gra.io.cloud.ovh.net/obj",
            Some("gra"),
        ),
        (
            "qingstor://mybucket",
            &[("zone", "pek3a")],
            "https://s3.pek3a.qsstor.com/mybucket/obj",
            Some("pek3a"),
        ),
        (
            "rustfs://mybucket",
            &[("endpoint", "http://127.0.0.1:9000")],
            "http://127.0.0.1:9000/mybucket/obj",
            Some("us-east-1"),
        ),
        (
            "scaleway://mybucket",
            &[("region", "fr-par")],
            "https://s3.fr-par.scw.cloud/mybucket/obj",
            Some("fr-par"),
        ),
        (
            "seaweedfs://mybucket",
            &[("endpoint", "http://127.0.0.1:8333")],
            "http://127.0.0.1:8333/mybucket/obj",
            Some("us-east-1"),
        ),
        (
            "spaces://mybucket",
            &[("datacenter", "nyc3")],
            "https://mybucket.nyc3.digitaloceanspaces.com/obj",
            Some("us-east-1"),
        ),
        (
            "spaces://mybucket",
            &[("datacenter", "nyc3"), ("region", "nyc3")],
            "https://mybucket.nyc3.digitaloceanspaces.com/obj",
            Some("nyc3"),
        ),
        (
            "spaces://mybucket",
            &[
                ("endpoint", "http://127.0.0.1:9000"),
                ("enable_virtual_host_style", "false"),
            ],
            "http://127.0.0.1:9000/mybucket/obj",
            Some("us-east-1"),
        ),
        (
            "tigris://mybucket",
            &[],
            "https://mybucket.t3.storage.dev/obj",
            Some("auto"),
        ),
        (
            "wasabi://mybucket",
            &[("region", "eu-west-2")],
            "https://s3.eu-west-2.wasabisys.com/mybucket/obj",
            Some("eu-west-2"),
        ),
    ];

    for &(uri, extra, expected_url, expected_region) in cases {
        let mut cfg = creds.to_vec();
        cfg.extend_from_slice(extra);
        let scheme = uri.split_once("://").unwrap().0;
        let (op, req, err) = capture_stat(uri, &cfg);
        assert_eq!(op.info().scheme(), scheme, "{uri}");
        assert_eq!(req.url, expected_url, "{uri}");
        assert_eq!(
            credential_region(req.auth.as_deref()).as_deref(),
            expected_region,
            "{uri}"
        );
        assert_eq!(err.kind(), opendal::ErrorKind::NotFound, "{uri}");
        let err_text = err.to_string();
        assert!(
            err_text.contains(&format!("service: {scheme}")),
            "{uri}: {err_text}"
        );
        assert!(!err_text.contains("service: s3"), "{uri}: {err_text}");
    }

    let (_, req, _) = capture_stat(
        "minio://mybucket",
        &[
            ("endpoint", "http://127.0.0.1:9000"),
            ("skip_signature", "true"),
            ("disable_config_load", "true"),
        ],
    );
    assert_eq!(req.url, "http://127.0.0.1:9000/mybucket/obj");
    assert!(req.auth.is_none());

    for (uri, extra) in [
        (
            "minio://mybucket",
            &[("endpoint", "http://127.0.0.1:9000")][..],
        ),
        ("tigris://mybucket", &[][..]),
        ("wasabi://mybucket", &[("region", "eu-west-2")][..]),
    ] {
        let mut cfg = creds.to_vec();
        cfg.extend_from_slice(extra);
        cfg.push(("session_token", "tok123"));
        let (_, req, _) = capture_stat(uri, &cfg);
        assert_eq!(req.token.as_deref(), Some("tok123"), "{uri}");
    }
}

#[cfg(all(
    feature = "services-exoscale",
    feature = "services-garage",
    feature = "services-hetzner",
    feature = "services-idrive-e2",
    feature = "services-ionos",
    feature = "services-minio",
    feature = "services-neon",
    feature = "services-qingstor",
    feature = "services-rustfs",
    feature = "services-seaweedfs",
    feature = "services-spaces",
))]
#[test]
fn mapped_schemes_preserve_validation_errors_and_capabilities() {
    for mapping in MAPPINGS {
        for forbidden in ["provider", "disable_ec2_metadata", "aws_region"] {
            let (code, message) = build(
                &format!("{}://mybucket", mapping.scheme),
                &[(forbidden, "x")],
            )
            .unwrap_err();
            assert_eq!(code, OdErrorCode::InvalidInput);
            assert!(
                message.contains(&format!("unknown field `{forbidden}`")),
                "{} {forbidden}: {message}",
                mapping.scheme
            );
        }
    }

    for (uri, key) in [
        ("seaweedfs://mybucket", "skip_signature"),
        ("garage://mybucket", "session_token"),
        ("exoscale://mybucket", "region"),
        ("qingstor://mybucket", "region"),
        ("idrive-e2://mybucket", "enable_virtual_host_style"),
        ("ionos://mybucket", "enable_virtual_host_style"),
        ("neon://mybucket", "enable_virtual_host_style"),
    ] {
        let (_, message) = build(uri, &[(key, "true")]).unwrap_err();
        assert!(
            message.contains(&format!("unknown field `{key}`")),
            "{uri} {key}: {message}"
        );
    }

    let required_cases: &[RequiredCase] = &[
        ("minio://mybucket", &[], "endpoint is required for MinIO"),
        ("neon://mybucket", &[], "endpoint is required"),
        (
            "neon://mybucket",
            &[("endpoint", "http://127.0.0.1:9000")],
            "region is required for a custom endpoint",
        ),
        (
            "hetzner://mybucket",
            &[],
            "location is required without endpoint",
        ),
        (
            "hetzner://mybucket",
            &[("endpoint", "http://127.0.0.1:9000")],
            "region or location is required for signing",
        ),
        (
            "spaces://mybucket",
            &[],
            "datacenter is required without endpoint",
        ),
        ("garage://mybucket", &[], "region must not be empty"),
        (
            "garage://mybucket",
            &[("region", "garage")],
            "endpoint must be an HTTP(S) base URL",
        ),
        (
            "rustfs://mybucket",
            &[],
            "endpoint must be an HTTP(S) base URL",
        ),
        (
            "seaweedfs://mybucket",
            &[],
            "endpoint must be an HTTP(S) base URL",
        ),
        ("exoscale://mybucket", &[], "zone must not be empty"),
        (
            "exoscale://mybucket",
            &[("endpoint", "http://127.0.0.1:9000")],
            "zone must not be empty",
        ),
        (
            "exoscale://mybucket",
            &[("zone", "BAD_ZONE")],
            "field: zone",
        ),
        ("qingstor://mybucket", &[], "zone must not be empty"),
        (
            "qingstor://mybucket",
            &[("endpoint", "http://127.0.0.1:9000")],
            "zone must not be empty",
        ),
        ("ionos://mybucket", &[], "region must not be empty"),
        (
            "ionos://mybucket",
            &[("region", "UPPER")],
            "expected a lowercase DNS label",
        ),
        ("wasabi://mybucket", &[], "region must not be empty"),
        (
            "wasabi://mybucket",
            &[("region", "UPPER")],
            "expected a lowercase DNS label",
        ),
        ("ovhcloud://mybucket", &[], "region must not be empty"),
        ("scaleway://mybucket", &[], "region must not be empty"),
        (
            "hetzner://mybucket",
            &[("location", "BAD_LOC")],
            "field: location",
        ),
        (
            "spaces://mybucket",
            &[("datacenter", "BAD_DC")],
            "field: datacenter",
        ),
    ];
    for &(uri, cfg, expected) in required_cases {
        let scheme = uri.split_once("://").unwrap().0;
        let (code, message) = build(uri, cfg).unwrap_err();
        assert_eq!(code, OdErrorCode::InvalidInput, "{uri}: {message}");
        assert!(message.contains(expected), "{uri}: {message}");
        assert!(
            message.contains(&format!("service: {scheme}")),
            "{uri}: {message}"
        );
        assert!(!message.contains("service: s3"), "{uri}: {message}");
    }

    let creds = [
        ("access_key_id", "ak"),
        ("secret_access_key", "sk"),
        ("disable_config_load", "true"),
        ("endpoint", "http://127.0.0.1:9000"),
    ];
    let minio = build("minio://mybucket", &creds).unwrap();
    assert!(minio.info().hints().shared());
    assert!(minio.info().hints().dir_stat());
    assert!(!minio.info().hints().file_and_dir_coexist());
    assert!(minio.info().capability().write_with_checksum());

    let seaweedfs = build("seaweedfs://mybucket", &creds).unwrap();
    assert!(seaweedfs.info().hints().shared());
    assert!(seaweedfs.info().hints().dir_stat());
    assert!(!seaweedfs.info().hints().file_and_dir_coexist());
    assert!(seaweedfs.info().capability().write_with_checksum());

    let mut garage_cfg = creds.to_vec();
    garage_cfg.push(("region", "garage"));
    let garage = build("garage://mybucket", &garage_cfg).unwrap();
    assert!(garage.info().hints().shared());
    assert!(garage.info().hints().dir_stat());
    assert!(garage.info().hints().file_and_dir_coexist());
    assert!(garage.info().capability().write_with_checksum());
    assert!(!garage.info().capability().stat_with_version());
    assert!(!garage.info().capability().read_with_version());
    assert!(!garage.info().capability().delete_with_version());
    assert!(garage.info().capability().list_with_versions());

    let rustfs = build("rustfs://mybucket", &creds).unwrap();
    assert!(rustfs.info().hints().file_and_dir_coexist());
    assert!(rustfs.info().capability().write_with_checksum());

    let exoscale = build(
        "exoscale://mybucket",
        &[
            ("zone", "ch-gva-2"),
            ("access_key_id", "ak"),
            ("secret_access_key", "sk"),
            ("disable_config_load", "true"),
        ],
    )
    .unwrap();
    assert!(exoscale.info().hints().file_and_dir_coexist());
    assert!(!exoscale.info().capability().write_with_checksum());
}

#[test]
fn required_url_schemes_report_missing_endpoint_with_non_dns_region() {
    for scheme in [
        "akamai",
        "garage",
        "ibm-cos",
        "idrive-e2",
        "rustfs",
        "seaweedfs",
    ] {
        let uri = format!("{scheme}://mybucket");
        let (code, message) = build(&uri, &[("region", "Bad_Region")]).unwrap_err();
        assert_eq!(code, OdErrorCode::InvalidInput, "{uri}: {message}");
        assert!(message.contains(INVALID_ENDPOINT_URL), "{uri}: {message}");
        assert!(
            message.contains(&format!("service: {scheme}")),
            "{uri}: {message}"
        );
        assert!(
            !message.contains("expected a lowercase DNS label"),
            "{uri}: {message}"
        );

        let op = build(
            &uri,
            &[
                ("endpoint", "https://storage.example.test"),
                ("region", "Bad_Region"),
                ("access_key_id", "ak"),
                ("secret_access_key", "sk"),
                ("disable_config_load", "true"),
            ],
        )
        .unwrap_or_else(|(_, msg)| panic!("{uri}: {msg}"));
        assert_eq!(op.info().scheme(), scheme);
    }
}

#[test]
fn s3_rejects_provider_option_and_query_param() {
    for (uri, cfg) in [
        (
            "s3://mybucket",
            &[("provider", "b2"), ("region", "us-west-004")][..],
        ),
        (
            "s3://mybucket",
            &[
                ("PROVIDER", "custom"),
                ("endpoint", "http://127.0.0.1:9000"),
            ][..],
        ),
        (
            "s3://mybucket",
            &[("provider", ""), ("region", "us-east-1")][..],
        ),
        (
            "s3://mybucket?provider=b2",
            &[("region", "us-west-004")][..],
        ),
    ] {
        let (code, message) = build(uri, cfg).unwrap_err();
        assert_eq!(code, OdErrorCode::InvalidInput, "{uri}: {message}");
        assert!(message.contains("provider"), "{uri}: {message}");
        assert!(message.contains("service: s3"), "{uri}: {message}");
        assert!(!message.contains("preset"), "{uri}: {message}");
    }

    let op = build(
        "s3://mybucket",
        &[
            ("region", "us-east-1"),
            ("access_key_id", "ak"),
            ("secret_access_key", "sk"),
            ("disable_config_load", "true"),
        ],
    )
    .unwrap();
    assert_eq!(op.info().scheme(), "s3");
}

#[test]
fn validate_dns_label_rejects_invalid_labels() {
    for valid in ["a", "fsn1", "ch-gva-2", "nyc3"] {
        assert!(validate_dns_label(valid, "hetzner", "location").is_ok());
    }
    for invalid in ["", " ", "FSN1", "-fsn1", "fsn1-", "a.b", &"a".repeat(64)] {
        assert!(validate_dns_label(invalid, "hetzner", "location").is_err());
    }
}

#[test]
fn every_mapping_has_unique_scheme_and_allowed_renamed_keys() {
    let mut seen = HashMap::new();
    for mapping in MAPPINGS {
        assert!(seen.insert(mapping.scheme, ()).is_none());
        assert!(!mapping.provider.is_empty());
        for &(from, _) in mapping.renamed_keys {
            assert!(
                COMMON_KEYS.contains(&from) || mapping.extra_keys.contains(&from),
                "{}: renamed key {from} not in allowed keys",
                mapping.scheme
            );
        }
    }
}
