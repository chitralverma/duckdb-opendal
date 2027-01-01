use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

use opendal::raw::{
    oio, OpCompose, OpCopy, OpCreateDir, OpList, OpPresign, OpRead, OpRename, OpRestore, OpStat,
    OpWrite, RpCreateDir, RpPresign, RpRename, RpRestore, RpStat, Service, ServiceInfo, Servicer,
};
use opendal::{
    Builder, Capability, Error, ErrorKind, Hints, OperationContext, Operator, OperatorUri,
};

use crate::error::{opendal_error_code, OdErrorCode};

const COMMON_KEYS: &[&str] = &[
    "root",
    "bucket",
    "endpoint",
    "access_key_id",
    "secret_access_key",
    "disable_config_load",
];

const INVALID_ENDPOINT_URL: &str =
    "endpoint must be an HTTP(S) base URL without credentials, a query, or a fragment";

#[allow(dead_code)]
#[derive(Clone, Copy)]
enum EndpointRule {
    Provider,
    RequiredUrl,
    Required(&'static str),
    Neon,
    Location {
        key: &'static str,
        host_suffix: &'static str,
    },
}

struct SchemeMapping {
    scheme: &'static str,
    provider: &'static str,
    extra_keys: &'static [&'static str],
    defaults: &'static [(&'static str, &'static str)],
    endpoint: EndpointRule,
}

const MAPPINGS: &[SchemeMapping] = &[
    #[cfg(feature = "services-akamai")]
    SchemeMapping {
        scheme: "akamai",
        provider: "custom",
        extra_keys: &["region", "enable_virtual_host_style"],
        defaults: &[
            ("region", "us-east-1"),
            ("enable_virtual_host_style", "true"),
        ],
        endpoint: EndpointRule::RequiredUrl,
    },
    #[cfg(feature = "services-exoscale")]
    SchemeMapping {
        scheme: "exoscale",
        provider: "exoscale",
        extra_keys: &["zone", "enable_virtual_host_style"],
        defaults: &[],
        endpoint: EndpointRule::Provider,
    },
    #[cfg(feature = "services-garage")]
    SchemeMapping {
        scheme: "garage",
        provider: "garage",
        extra_keys: &["region", "enable_virtual_host_style"],
        defaults: &[],
        endpoint: EndpointRule::RequiredUrl,
    },
    #[cfg(feature = "services-hetzner")]
    SchemeMapping {
        scheme: "hetzner",
        provider: "hetzner",
        extra_keys: &["location", "region", "enable_virtual_host_style"],
        defaults: &[],
        endpoint: EndpointRule::Location {
            key: "location",
            host_suffix: "your-objectstorage.com",
        },
    },
    #[cfg(feature = "services-ibm-cos")]
    SchemeMapping {
        scheme: "ibm-cos",
        provider: "custom",
        extra_keys: &["region", "enable_virtual_host_style"],
        defaults: &[("region", "us-standard")],
        endpoint: EndpointRule::RequiredUrl,
    },
    #[cfg(feature = "services-idrive-e2")]
    SchemeMapping {
        scheme: "idrive-e2",
        provider: "custom",
        extra_keys: &["region"],
        defaults: &[("region", "us-east-1")],
        endpoint: EndpointRule::RequiredUrl,
    },
    #[cfg(feature = "services-ionos")]
    SchemeMapping {
        scheme: "ionos",
        provider: "ionos",
        extra_keys: &["region"],
        defaults: &[],
        endpoint: EndpointRule::Provider,
    },
    #[cfg(feature = "services-minio")]
    SchemeMapping {
        scheme: "minio",
        provider: "minio",
        extra_keys: &[
            "region",
            "enable_virtual_host_style",
            "session_token",
            "skip_signature",
        ],
        defaults: &[],
        endpoint: EndpointRule::Required("endpoint is required for MinIO"),
    },
    #[cfg(feature = "services-neon")]
    SchemeMapping {
        scheme: "neon",
        provider: "custom",
        extra_keys: &["region"],
        defaults: &[],
        endpoint: EndpointRule::Neon,
    },
    #[cfg(feature = "services-ovhcloud")]
    SchemeMapping {
        scheme: "ovhcloud",
        provider: "ovhcloud",
        extra_keys: &["region", "enable_virtual_host_style"],
        defaults: &[],
        endpoint: EndpointRule::Provider,
    },
    #[cfg(feature = "services-qingstor")]
    SchemeMapping {
        scheme: "qingstor",
        provider: "qingstor",
        extra_keys: &["zone", "enable_virtual_host_style"],
        defaults: &[],
        endpoint: EndpointRule::Provider,
    },
    #[cfg(feature = "services-rustfs")]
    SchemeMapping {
        scheme: "rustfs",
        provider: "rustfs",
        extra_keys: &["region", "enable_virtual_host_style"],
        defaults: &[("region", "us-east-1")],
        endpoint: EndpointRule::RequiredUrl,
    },
    #[cfg(feature = "services-scaleway")]
    SchemeMapping {
        scheme: "scaleway",
        provider: "scaleway",
        extra_keys: &["region", "enable_virtual_host_style"],
        defaults: &[],
        endpoint: EndpointRule::Provider,
    },
    #[cfg(feature = "services-seaweedfs")]
    SchemeMapping {
        scheme: "seaweedfs",
        provider: "seaweedfs",
        extra_keys: &["region", "enable_virtual_host_style"],
        defaults: &[("region", "us-east-1")],
        endpoint: EndpointRule::RequiredUrl,
    },
    #[cfg(feature = "services-spaces")]
    SchemeMapping {
        scheme: "spaces",
        provider: "spaces",
        extra_keys: &["datacenter", "region", "enable_virtual_host_style"],
        defaults: &[("region", "us-east-1")],
        endpoint: EndpointRule::Location {
            key: "datacenter",
            host_suffix: "digitaloceanspaces.com",
        },
    },
    #[cfg(feature = "services-tigris")]
    SchemeMapping {
        scheme: "tigris",
        provider: "custom",
        extra_keys: &["region", "enable_virtual_host_style", "session_token"],
        defaults: &[
            ("endpoint", "https://t3.storage.dev"),
            ("region", "auto"),
            ("enable_virtual_host_style", "true"),
        ],
        endpoint: EndpointRule::Provider,
    },
    #[cfg(feature = "services-wasabi")]
    SchemeMapping {
        scheme: "wasabi",
        provider: "wasabi",
        extra_keys: &["region", "enable_virtual_host_style", "session_token"],
        defaults: &[],
        endpoint: EndpointRule::Provider,
    },
];

static SUPPORTED_SCHEMES: OnceLock<(HashSet<String>, Vec<String>)> = OnceLock::new();

pub(crate) fn supported_schemes() -> &'static (HashSet<String>, Vec<String>) {
    SUPPORTED_SCHEMES.get_or_init(|| {
        // Static-library consumers cannot rely on OpenDAL's ctor registration.
        opendal::init_default_registry();
        let mut set = opendal::OperatorRegistry::get().schemes();
        // OpenDAL's `services-s3` registers s3, r2, oci and supabase together;
        // expose only the schemes enabled by this crate's Cargo features.
        set.remove("supabase");
        if !cfg!(feature = "services-s3") {
            set.remove("s3");
        }
        if !cfg!(feature = "services-r2") {
            set.remove("r2");
        }
        if !cfg!(feature = "services-oci") {
            set.remove("oci");
        }
        for mapping in MAPPINGS {
            set.insert(mapping.scheme.to_owned());
        }
        let mut sorted: Vec<_> = set.iter().cloned().collect();
        sorted.sort();
        (set, sorted)
    })
}

pub(crate) fn is_supported(scheme: &str) -> bool {
    supported_schemes().0.contains(scheme)
}

pub(crate) fn build_operator(parsed: OperatorUri) -> Result<Operator, (OdErrorCode, String)> {
    let scheme = parsed.scheme();
    let mapping = MAPPINGS.iter().find(|entry| entry.scheme == scheme);
    let result = match mapping {
        Some(mapping) => build_mapped_operator(mapping, parsed),
        None if !is_supported(scheme) => Err(Error::new(
            ErrorKind::Unsupported,
            "scheme is not registered",
        )
        .with_operation("OperatorRegistry::load")
        .with_context("scheme", scheme)),
        None if scheme == "s3" && parsed.options().contains_key("provider") => Err(config_error(
            "s3",
            "unsupported config key `provider`; use the service's own scheme instead",
        )),
        None => Operator::from_uri(parsed),
    };
    result.map_err(|error| {
        let mut message = error.to_string();
        if let Some(mapping) = mapping {
            message = message.replace("service: s3", &format!("service: {}", mapping.scheme));
            if mapping.extra_keys.contains(&"zone") {
                message = message
                    .replace("field: region", "field: zone")
                    .replace("=> region must", "=> zone must");
            }
        }
        (opendal_error_code(&error), message)
    })
}

fn build_mapped_operator(
    mapping: &SchemeMapping,
    parsed: OperatorUri,
) -> opendal::Result<Operator> {
    let mut options = parsed.options().clone();
    validate_keys(mapping, &options)?;

    if let Some(name) = parsed.name() {
        options.insert("bucket".to_owned(), name.to_owned());
    }
    if let Some(root) = parsed.root() {
        options.insert("root".to_owned(), root.to_owned());
    }
    if let Some(zone) = options.remove("zone") {
        options.insert("region".to_owned(), zone);
    }
    for &(key, value) in mapping.defaults {
        if is_empty(&options, key) {
            options.insert(key.to_owned(), value.to_owned());
        }
    }
    apply_endpoint_rule(mapping, &mut options)?;
    options.insert("provider".to_owned(), mapping.provider.to_owned());

    let op = Operator::from_uri(OperatorUri::new("s3", options)?)?;
    let inner = op.base_service().clone();
    let info = ServiceInfo::new(mapping.scheme, inner.info().root(), inner.info().name());
    Operator::new(SchemeBuilder(Some(SchemeService { inner, info })))
}

fn validate_keys(
    mapping: &SchemeMapping,
    options: &HashMap<String, String>,
) -> opendal::Result<()> {
    let expected = [COMMON_KEYS, mapping.extra_keys].concat();
    let unknown = options
        .keys()
        .filter(|key| !expected.contains(&key.as_str()))
        .min();
    match unknown {
        None => Ok(()),
        Some(unknown) => Err(Error::new(
            ErrorKind::ConfigInvalid,
            format!(
                "failed to deserialize config, source: unknown field `{unknown}`, expected one of `{}`",
                expected.join("`, `")
            ),
        )),
    }
}

fn apply_endpoint_rule(
    mapping: &SchemeMapping,
    options: &mut HashMap<String, String>,
) -> opendal::Result<()> {
    let error = |message: &str| config_error(mapping.scheme, message);
    let is_blank = |key| options.get(key).is_none_or(|value| value.trim().is_empty());
    match mapping.endpoint {
        EndpointRule::RequiredUrl if is_blank("endpoint") && !is_blank("region") => {
            return Err(error(INVALID_ENDPOINT_URL));
        }
        EndpointRule::Required(message) if is_blank("endpoint") => return Err(error(message)),
        EndpointRule::Neon if is_blank("endpoint") => return Err(error("endpoint is required")),
        EndpointRule::Neon if is_empty(options, "region") => {
            let region = neon_region(&options["endpoint"])
                .ok_or_else(|| error("region is required for a custom endpoint"))?;
            options.insert("region".to_owned(), region);
        }
        EndpointRule::Location { key, host_suffix } => {
            let location = options.remove(key).filter(|value| !value.is_empty());
            if is_empty(options, "endpoint") {
                let location = location
                    .as_deref()
                    .ok_or_else(|| error(&format!("{key} is required without endpoint")))?;
                if !is_dns_label(location) {
                    return Err(error("expected a lowercase DNS label").with_context("field", key));
                }
                let endpoint = format!("https://{location}.{host_suffix}");
                options.insert("endpoint".to_owned(), endpoint);
            }
            if is_empty(options, "region") {
                let region = location
                    .ok_or_else(|| error(&format!("region or {key} is required for signing")))?;
                options.insert("region".to_owned(), region);
            }
        }
        _ => {}
    }
    Ok(())
}

fn is_empty(options: &HashMap<String, String>, key: &str) -> bool {
    options.get(key).is_none_or(String::is_empty)
}

fn config_error(scheme: &'static str, message: &str) -> Error {
    Error::new(ErrorKind::ConfigInvalid, message)
        .with_operation("Builder::build")
        .with_context("service", scheme)
}

fn is_dns_label(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 63
        && !value.starts_with('-')
        && !value.ends_with('-')
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

fn neon_region(endpoint: &str) -> Option<String> {
    let endpoint = opendal::raw::parse_http_endpoint(endpoint, None).ok()?;
    let host = endpoint.host()?.strip_suffix(".aws.neon.tech")?;
    let (_, region) = host.split_once(".storage.")?.1.split_once('.')?;
    (endpoint.scheme_str() == Some("https") && !region.is_empty()).then(|| region.to_owned())
}

#[derive(Debug)]
struct SchemeService {
    inner: Servicer,
    info: ServiceInfo,
}

impl Service for SchemeService {
    type Reader = oio::Reader;
    type Writer = oio::Writer;
    type Lister = oio::Lister;
    type Deleter = oio::Deleter;
    type Copier = oio::Copier;
    type Composer = oio::Composer;

    fn info(&self) -> ServiceInfo {
        self.info.clone()
    }

    fn capability(&self) -> Capability {
        self.inner.capability()
    }

    fn hints(&self) -> Hints {
        self.inner.hints()
    }

    async fn create_dir(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpCreateDir,
    ) -> opendal::Result<RpCreateDir> {
        self.inner.create_dir(ctx, path, args).await
    }

    async fn stat(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpStat,
    ) -> opendal::Result<RpStat> {
        self.inner.stat(ctx, path, args).await
    }

    fn read(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpRead,
    ) -> opendal::Result<oio::Reader> {
        self.inner.read(ctx, path, args)
    }

    fn write(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpWrite,
    ) -> opendal::Result<oio::Writer> {
        self.inner.write(ctx, path, args)
    }

    fn delete(&self, ctx: &OperationContext) -> opendal::Result<oio::Deleter> {
        self.inner.delete(ctx)
    }

    fn list(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpList,
    ) -> opendal::Result<oio::Lister> {
        self.inner.list(ctx, path, args)
    }

    fn copy(
        &self,
        ctx: &OperationContext,
        from: &str,
        to: &str,
        args: OpCopy,
    ) -> opendal::Result<oio::Copier> {
        self.inner.copy(ctx, from, to, args)
    }

    fn compose(
        &self,
        ctx: &OperationContext,
        to: &str,
        args: OpCompose,
    ) -> opendal::Result<oio::Composer> {
        self.inner.compose(ctx, to, args)
    }

    async fn rename(
        &self,
        ctx: &OperationContext,
        from: &str,
        to: &str,
        args: OpRename,
    ) -> opendal::Result<RpRename> {
        self.inner.rename(ctx, from, to, args).await
    }

    async fn restore(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpRestore,
    ) -> opendal::Result<RpRestore> {
        self.inner.restore(ctx, path, args).await
    }

    async fn presign(
        &self,
        ctx: &OperationContext,
        path: &str,
        args: OpPresign,
    ) -> opendal::Result<RpPresign> {
        self.inner.presign(ctx, path, args).await
    }
}

#[derive(Debug, Default)]
struct SchemeBuilder(Option<SchemeService>);

impl Builder for SchemeBuilder {
    type Config = ();

    fn build(mut self) -> opendal::Result<impl Service> {
        self.0
            .take()
            .ok_or_else(|| Error::new(ErrorKind::Unexpected, "scheme builder is empty"))
    }
}

#[cfg(test)]
mod tests;
