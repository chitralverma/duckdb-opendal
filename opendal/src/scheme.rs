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

type RegionDeriver = fn(&str) -> Result<String, &'static str>;

#[allow(dead_code)]
#[derive(Clone, Copy)]
enum EndpointRule {
    Provider,
    RequiredUrl,
    Required {
        missing_error: &'static str,
        derive_region: Option<RegionDeriver>,
    },
    Location {
        key: &'static str,
        host_suffix: &'static str,
        missing_error: &'static str,
        default_region: Option<&'static str>,
        missing_region_error: Option<&'static str>,
    },
}

struct SchemeMapping {
    scheme: &'static str,
    target: &'static str,
    provider: &'static str,
    extra_keys: &'static [&'static str],
    renamed_keys: &'static [(&'static str, &'static str)],
    defaults: &'static [(&'static str, &'static str)],
    endpoint: EndpointRule,
}

const MAPPINGS: &[SchemeMapping] = &[
    #[cfg(feature = "services-akamai")]
    SchemeMapping {
        scheme: "akamai",
        target: "s3",
        provider: "custom",
        extra_keys: &["region", "enable_virtual_host_style"],
        renamed_keys: &[],
        defaults: &[
            ("region", "us-east-1"),
            ("enable_virtual_host_style", "true"),
        ],
        endpoint: EndpointRule::RequiredUrl,
    },
    #[cfg(feature = "services-exoscale")]
    SchemeMapping {
        scheme: "exoscale",
        target: "s3",
        provider: "exoscale",
        extra_keys: &["zone", "enable_virtual_host_style"],
        renamed_keys: &[("zone", "region")],
        defaults: &[],
        endpoint: EndpointRule::Provider,
    },
    #[cfg(feature = "services-garage")]
    SchemeMapping {
        scheme: "garage",
        target: "s3",
        provider: "garage",
        extra_keys: &["region", "enable_virtual_host_style"],
        renamed_keys: &[],
        defaults: &[],
        endpoint: EndpointRule::RequiredUrl,
    },
    #[cfg(feature = "services-hetzner")]
    SchemeMapping {
        scheme: "hetzner",
        target: "s3",
        provider: "hetzner",
        extra_keys: &["location", "region", "enable_virtual_host_style"],
        renamed_keys: &[],
        defaults: &[],
        endpoint: EndpointRule::Location {
            key: "location",
            host_suffix: "your-objectstorage.com",
            missing_error: "location is required without endpoint",
            default_region: None,
            missing_region_error: Some("region or location is required for signing"),
        },
    },
    #[cfg(feature = "services-ibm-cos")]
    SchemeMapping {
        scheme: "ibm-cos",
        target: "s3",
        provider: "custom",
        extra_keys: &["region", "enable_virtual_host_style"],
        renamed_keys: &[],
        defaults: &[("region", "us-standard")],
        endpoint: EndpointRule::RequiredUrl,
    },
    #[cfg(feature = "services-idrive-e2")]
    SchemeMapping {
        scheme: "idrive-e2",
        target: "s3",
        provider: "custom",
        extra_keys: &["region"],
        renamed_keys: &[],
        defaults: &[("region", "us-east-1")],
        endpoint: EndpointRule::RequiredUrl,
    },
    #[cfg(feature = "services-ionos")]
    SchemeMapping {
        scheme: "ionos",
        target: "s3",
        provider: "ionos",
        extra_keys: &["region"],
        renamed_keys: &[],
        defaults: &[],
        endpoint: EndpointRule::Provider,
    },
    #[cfg(feature = "services-minio")]
    SchemeMapping {
        scheme: "minio",
        target: "s3",
        provider: "minio",
        extra_keys: &[
            "region",
            "enable_virtual_host_style",
            "session_token",
            "skip_signature",
        ],
        renamed_keys: &[],
        defaults: &[],
        endpoint: EndpointRule::Required {
            missing_error: "endpoint is required for MinIO",
            derive_region: None,
        },
    },
    #[cfg(feature = "services-neon")]
    SchemeMapping {
        scheme: "neon",
        target: "s3",
        provider: "custom",
        extra_keys: &["region"],
        renamed_keys: &[],
        defaults: &[],
        endpoint: EndpointRule::Required {
            missing_error: "endpoint is required",
            derive_region: Some(neon_region),
        },
    },
    #[cfg(feature = "services-ovhcloud")]
    SchemeMapping {
        scheme: "ovhcloud",
        target: "s3",
        provider: "ovhcloud",
        extra_keys: &["region", "enable_virtual_host_style"],
        renamed_keys: &[],
        defaults: &[],
        endpoint: EndpointRule::Provider,
    },
    #[cfg(feature = "services-qingstor")]
    SchemeMapping {
        scheme: "qingstor",
        target: "s3",
        provider: "qingstor",
        extra_keys: &["zone", "enable_virtual_host_style"],
        renamed_keys: &[("zone", "region")],
        defaults: &[],
        endpoint: EndpointRule::Provider,
    },
    #[cfg(feature = "services-rustfs")]
    SchemeMapping {
        scheme: "rustfs",
        target: "s3",
        provider: "rustfs",
        extra_keys: &["region", "enable_virtual_host_style"],
        renamed_keys: &[],
        defaults: &[],
        endpoint: EndpointRule::RequiredUrl,
    },
    #[cfg(feature = "services-scaleway")]
    SchemeMapping {
        scheme: "scaleway",
        target: "s3",
        provider: "scaleway",
        extra_keys: &["region", "enable_virtual_host_style"],
        renamed_keys: &[],
        defaults: &[],
        endpoint: EndpointRule::Provider,
    },
    #[cfg(feature = "services-seaweedfs")]
    SchemeMapping {
        scheme: "seaweedfs",
        target: "s3",
        provider: "seaweedfs",
        extra_keys: &["region", "enable_virtual_host_style"],
        renamed_keys: &[],
        defaults: &[],
        endpoint: EndpointRule::RequiredUrl,
    },
    #[cfg(feature = "services-spaces")]
    SchemeMapping {
        scheme: "spaces",
        target: "s3",
        provider: "spaces",
        extra_keys: &["datacenter", "region", "enable_virtual_host_style"],
        renamed_keys: &[],
        defaults: &[],
        endpoint: EndpointRule::Location {
            key: "datacenter",
            host_suffix: "digitaloceanspaces.com",
            missing_error: "datacenter is required without endpoint",
            default_region: Some("us-east-1"),
            missing_region_error: None,
        },
    },
    #[cfg(feature = "services-tigris")]
    SchemeMapping {
        scheme: "tigris",
        target: "s3",
        provider: "custom",
        extra_keys: &["region", "enable_virtual_host_style", "session_token"],
        renamed_keys: &[],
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
        target: "s3",
        provider: "wasabi",
        extra_keys: &["region", "enable_virtual_host_style", "session_token"],
        renamed_keys: &[],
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
    if !is_supported(scheme) {
        let error = Error::new(ErrorKind::Unsupported, "scheme is not registered")
            .with_operation("OperatorRegistry::load")
            .with_context("scheme", scheme);
        return Err((opendal_error_code(&error), error.to_string()));
    }
    let Some(mapping) = MAPPINGS.iter().find(|entry| entry.scheme == scheme) else {
        if scheme == "s3" && parsed.options().contains_key("provider") {
            return Err(config_error(
                "s3",
                "unsupported config key `provider`; use the service's own scheme instead",
            ));
        }
        return Operator::from_uri(parsed)
            .map_err(|error| (opendal_error_code(&error), error.to_string()));
    };
    build_mapped_operator(mapping, parsed)
}

fn build_mapped_operator(
    mapping: &SchemeMapping,
    parsed: OperatorUri,
) -> Result<Operator, (OdErrorCode, String)> {
    let mut options = parsed.options().clone();
    validate_keys(mapping, &options)?;

    if let Some(name) = parsed.name() {
        options.insert("bucket".to_owned(), name.to_owned());
    }
    if let Some(root) = parsed.root() {
        options.insert("root".to_owned(), root.to_owned());
    }

    let mut field_alias = None;
    for &(from, to) in mapping.renamed_keys {
        if to == "region" {
            field_alias = Some(from);
        }
        if let Some(value) = options.remove(from) {
            options.insert(to.to_owned(), value);
        }
    }

    for &(key, value) in mapping.defaults {
        if non_empty(&options, key).is_none() {
            options.insert(key.to_owned(), value.to_owned());
        }
    }

    apply_endpoint_rule(mapping, &mut options, &mut field_alias)?;
    options.insert("provider".to_owned(), mapping.provider.to_owned());

    let target_uri = OperatorUri::new(mapping.target, options)
        .map_err(|error| rewrite_build_error(mapping, field_alias, error))?;
    let op = Operator::from_uri(target_uri)
        .map_err(|error| rewrite_build_error(mapping, field_alias, error))?;
    let base = op.base_service().clone();
    let base_info = base.info();
    let wrapped = SchemeService {
        info: ServiceInfo::new(mapping.scheme, base_info.root(), base_info.name()),
        inner: base,
    };
    Operator::new(SchemeBuilder(Some(wrapped)))
        .map_err(|error| (opendal_error_code(&error), error.to_string()))
}

fn validate_keys(
    mapping: &SchemeMapping,
    options: &HashMap<String, String>,
) -> Result<(), (OdErrorCode, String)> {
    let unknown = options
        .keys()
        .filter(|key| {
            let key = key.as_str();
            !COMMON_KEYS.contains(&key) && !mapping.extra_keys.contains(&key)
        })
        .min();
    if let Some(unknown) = unknown {
        let expected = COMMON_KEYS
            .iter()
            .chain(mapping.extra_keys.iter())
            .map(|key| format!("`{key}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let error = Error::new(
            ErrorKind::ConfigInvalid,
            format!(
                "failed to deserialize config, source: unknown field `{unknown}`, expected one of {expected}"
            ),
        );
        return Err((opendal_error_code(&error), error.to_string()));
    }
    Ok(())
}

fn apply_endpoint_rule(
    mapping: &SchemeMapping,
    options: &mut HashMap<String, String>,
    field_alias: &mut Option<&'static str>,
) -> Result<(), (OdErrorCode, String)> {
    match mapping.endpoint {
        EndpointRule::Provider => Ok(()),
        EndpointRule::RequiredUrl => {
            let has_endpoint = options
                .get("endpoint")
                .is_some_and(|value| !value.trim().is_empty());
            let has_region = options
                .get("region")
                .is_some_and(|value| !value.trim().is_empty());
            if !has_endpoint && has_region {
                return Err(config_error(mapping.scheme, INVALID_ENDPOINT_URL));
            }
            Ok(())
        }
        EndpointRule::Required {
            missing_error,
            derive_region,
        } => {
            let endpoint = options.get("endpoint").map(String::as_str).unwrap_or("");
            if endpoint.trim().is_empty() {
                return Err(config_error(mapping.scheme, missing_error));
            }
            if let Some(derive) = derive_region {
                if non_empty(options, "region").is_none() {
                    let region =
                        derive(endpoint).map_err(|msg| config_error(mapping.scheme, msg))?;
                    options.insert("region".to_owned(), region);
                }
            }
            Ok(())
        }
        EndpointRule::Location {
            key,
            host_suffix,
            missing_error,
            default_region,
            missing_region_error,
        } => {
            let location = options.remove(key).filter(|value| !value.is_empty());
            let has_endpoint = non_empty(options, "endpoint").is_some();
            let has_region = non_empty(options, "region").is_some();
            if !has_endpoint {
                let Some(location) = location else {
                    return Err(config_error(mapping.scheme, missing_error));
                };
                if has_region || location.trim().is_empty() {
                    validate_dns_label(&location, mapping.scheme, key)?;
                    options.insert(
                        "endpoint".to_owned(),
                        format!("https://{location}.{host_suffix}"),
                    );
                } else {
                    options.insert("region".to_owned(), location);
                    *field_alias = Some(key);
                }
            } else if !has_region {
                if let Some(default) = default_region {
                    options.insert("region".to_owned(), default.to_owned());
                } else if let Some(location) = location {
                    options.insert("region".to_owned(), location);
                } else if let Some(message) = missing_region_error {
                    return Err(config_error(mapping.scheme, message));
                }
            }
            Ok(())
        }
    }
}

fn non_empty<'a>(options: &'a HashMap<String, String>, key: &str) -> Option<&'a str> {
    options
        .get(key)
        .map(String::as_str)
        .filter(|value| !value.is_empty())
}

fn config_error(scheme: &'static str, message: &'static str) -> (OdErrorCode, String) {
    let error = Error::new(ErrorKind::ConfigInvalid, message)
        .with_operation("Builder::build")
        .with_context("service", scheme);
    (opendal_error_code(&error), error.to_string())
}

fn validate_dns_label(
    value: &str,
    scheme: &'static str,
    field: &'static str,
) -> Result<(), (OdErrorCode, String)> {
    let bytes = value.as_bytes();
    if bytes.len() <= 63
        && bytes.first().is_some_and(u8::is_ascii_alphanumeric)
        && bytes.last().is_some_and(u8::is_ascii_alphanumeric)
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || *byte == b'-')
    {
        return Ok(());
    }
    let error = Error::new(ErrorKind::ConfigInvalid, "expected a lowercase DNS label")
        .with_operation("Builder::build")
        .with_context("service", scheme)
        .with_context("field", field);
    Err((opendal_error_code(&error), error.to_string()))
}

#[cfg(feature = "services-neon")]
fn neon_region(endpoint: &str) -> Result<String, &'static str> {
    let parsed = opendal::raw::parse_http_endpoint(endpoint, None)
        .map_err(|_| "region is required for a custom endpoint")?;
    if parsed.scheme_str() != Some("https") {
        return Err("region is required for a custom endpoint");
    }
    parsed
        .host()
        .and_then(|host| host.strip_suffix(".aws.neon.tech"))
        .and_then(|value| value.split_once(".storage."))
        .and_then(|(_, value)| value.split_once('.'))
        .map(|(_, region)| region.to_owned())
        .filter(|region| !region.is_empty())
        .ok_or("region is required for a custom endpoint")
}

fn rewrite_build_error(
    mapping: &SchemeMapping,
    field_alias: Option<&'static str>,
    error: Error,
) -> (OdErrorCode, String) {
    let mut message = error.to_string();
    let target_ctx = format!("service: {}", mapping.target);
    let scheme_ctx = format!("service: {}", mapping.scheme);
    message = message.replace(&target_ctx, &scheme_ctx);
    if let Some(field) = field_alias {
        message = message.replace("field: region", &format!("field: {field}"));
        message = message.replace(
            "=> region must not be empty",
            &format!("=> {field} must not be empty"),
        );
    }
    if matches!(mapping.endpoint, EndpointRule::RequiredUrl) {
        message = message.replace(
            "=> endpoint is required for this provider",
            &format!("=> {INVALID_ENDPOINT_URL}"),
        );
    }
    (opendal_error_code(&error), message)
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
