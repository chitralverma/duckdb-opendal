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
            .body(HttpBody::empty())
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

#[cfg(feature = "default")]
#[test]
fn supported_schemes_are_the_documented_set() {
    let (code, message) = build("supabase://bucket", &[]).unwrap_err();
    assert_eq!(code, OdErrorCode::Unsupported);
    assert!(message.contains("supabase"), "{message}");

    assert_eq!(
        supported_schemes().1.as_slice(),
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

#[cfg(feature = "default")]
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
            &[
                ("endpoint", "http://127.0.0.1:3900"),
                ("region", "My_Region"),
            ],
            "http://127.0.0.1:3900/mybucket/obj",
            Some("My_Region"),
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

#[cfg(feature = "default")]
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
            &[("region", "Bad_Region")],
            INVALID_ENDPOINT_URL,
        ),
        ("exoscale://mybucket", &[], "zone must not be empty"),
        (
            "exoscale://mybucket",
            &[("zone", "BAD_ZONE")],
            "field: zone",
        ),
        (
            "wasabi://mybucket",
            &[("region", "UPPER")],
            "expected a lowercase DNS label",
        ),
        (
            "hetzner://mybucket",
            &[("location", "BAD_LOC")],
            "field: location",
        ),
        (
            "spaces://mybucket",
            &[("datacenter", "a.b"), ("region", "nyc3")],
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

    for (scheme, region_key, checksum, coexist, versions) in [
        ("minio", "region", true, false, true),
        ("seaweedfs", "region", true, false, true),
        ("garage", "region", true, true, false),
        ("rustfs", "region", true, true, true),
        ("exoscale", "zone", false, true, true),
    ] {
        let cfg = [
            ("access_key_id", "ak"),
            ("secret_access_key", "sk"),
            ("disable_config_load", "true"),
            ("endpoint", "http://127.0.0.1:9000"),
            (region_key, "r1"),
        ];
        let info = build(&format!("{scheme}://mybucket"), &cfg).unwrap().info();
        let (cap, hints) = (info.capability(), info.hints());
        assert!(hints.shared() && hints.dir_stat(), "{scheme}");
        assert_eq!(hints.file_and_dir_coexist(), coexist, "{scheme}");
        assert_eq!(cap.write_with_checksum(), checksum, "{scheme}");
        assert_eq!(cap.read_with_version(), versions, "{scheme}");
    }
}

#[test]
fn s3_rejects_the_provider_key() {
    let (code, message) = build("s3://mybucket", &[("PROVIDER", "b2")]).unwrap_err();
    assert_eq!(code, OdErrorCode::InvalidInput);
    assert!(
        message.contains("unsupported config key `provider`"),
        "{message}"
    );
    assert!(message.contains("service: s3"), "{message}");
}
