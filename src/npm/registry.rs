use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use crate::{
    catalog::Compatibility,
    catalog_providers,
    error::{NodgetError, Result},
    http, report,
};

use super::{DEFAULT_REGISTRY, PackageSearchMatch};

/// The registry Nodget resolves packages against. `NODGET_NPM_REGISTRY` points it
/// at a mirror or a hermetic test registry.
pub(crate) fn resolution_registry() -> Result<String> {
    match std::env::var("NODGET_NPM_REGISTRY") {
        Ok(url) => catalog_providers::validate_registry_url(&url),
        Err(_) => Ok(DEFAULT_REGISTRY.to_string()),
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct SearchResponse {
    pub(super) objects: Vec<SearchObject>,
}

#[derive(Debug, Deserialize)]
pub(super) struct SearchObject {
    pub(super) package: SearchPackage,
    pub(super) score: SearchScore,
}

#[derive(Debug, Deserialize)]
pub(super) struct SearchPackage {
    pub(super) name: String,
    pub(super) version: String,
    pub(super) description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct SearchScore {
    #[serde(rename = "final")]
    pub(super) final_score: f64,
}

/// The abbreviated packument only names versions and dist-tags here. It omits
/// `scripts`, so a version's scan input always comes from its full document.
#[derive(Debug, Deserialize)]
pub(super) struct PackageMetadata {
    #[serde(rename = "dist-tags")]
    pub(super) dist_tags: HashMap<String, String>,
    pub(super) versions: BTreeMap<String, serde::de::IgnoredAny>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct PackageVersion {
    pub(super) name: String,
    pub(super) version: String,
    #[serde(
        rename = "_npmUser",
        default,
        deserialize_with = "registry_user",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) publisher: Option<RegistryUser>,
    #[serde(default, deserialize_with = "lenient_string")]
    pub(super) description: Option<String>,
    pub(super) homepage: Option<serde_json::Value>,
    pub(super) license: Option<serde_json::Value>,
    #[serde(default, deserialize_with = "lenient_bin")]
    pub(super) bin: Option<BinField>,
    #[serde(default, deserialize_with = "lenient_string_list")]
    pub(super) os: Option<Vec<String>>,
    #[serde(default, deserialize_with = "lenient_string_list")]
    pub(super) cpu: Option<Vec<String>>,
    #[serde(default, deserialize_with = "lenient_object")]
    pub(super) engines: Option<BTreeMap<String, serde_json::Value>>,
    #[serde(default, deserialize_with = "lenient_string_list")]
    pub(super) keywords: Option<Vec<String>>,
    #[serde(default, deserialize_with = "lenient_string_map")]
    pub(super) scripts: Option<HashMap<String, String>>,
    #[serde(
        default,
        rename = "hasInstallScript",
        deserialize_with = "lenient_bool",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) has_install_script: Option<bool>,
    #[serde(
        default,
        deserialize_with = "lenient_bool",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) gypfile: Option<bool>,
    #[serde(default, deserialize_with = "lenient_string_map")]
    pub(super) dependencies: Option<HashMap<String, String>>,
    #[serde(
        default,
        rename = "optionalDependencies",
        deserialize_with = "lenient_string_map"
    )]
    pub(super) optional_dependencies: Option<HashMap<String, String>>,
    #[serde(
        default,
        rename = "peerDependencies",
        deserialize_with = "lenient_string_map"
    )]
    pub(super) peer_dependencies: Option<HashMap<String, String>>,
    // a tarball's own package.json has no `dist`
    #[serde(default)]
    pub(super) dist: PackageDist,
}

// keep only the registry's account name in the version cache
#[derive(Debug, Clone, Deserialize, Serialize)]
pub(super) struct RegistryUser {
    pub(super) name: String,
}

fn registry_user<'de, D>(deserializer: D) -> std::result::Result<Option<RegistryUser>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value::<RegistryUser>(value)
        .ok()
        .filter(|user| !user.name.trim().is_empty()))
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub(super) struct PackageDist {
    pub(super) tarball: Option<String>,
    pub(super) integrity: Option<String>,
    pub(super) shasum: Option<String>,
    #[serde(rename = "fileCount")]
    pub(super) file_count: Option<u64>,
    #[serde(rename = "unpackedSize")]
    pub(super) unpacked_size: Option<u64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
pub(super) enum BinField {
    Path(String),
    Map(BTreeMap<String, String>),
}

/// Registry metadata is author-controlled, so any field can arrive with an
/// unexpected JSON type. Decode the shapes npm documents and treat everything
/// else as absent instead of failing the whole packument.
pub(super) fn lenient_string<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::String(text)) => Some(text),
        _ => None,
    })
}

pub(super) fn lenient_string_list<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<Vec<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::String(text)) => Some(vec![text]),
        Some(serde_json::Value::Array(items)) => Some(
            items
                .into_iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect(),
        ),
        _ => None,
    })
}

/// Keep the string entries of an object. npm drops non-string scripts and
/// dependency specs too, so nothing dropped here would run.
pub(super) fn lenient_string_map<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<HashMap<String, String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::Object(entries)) => Some(
            entries
                .into_iter()
                .filter_map(|(key, value)| match value {
                    serde_json::Value::String(text) => Some((key, text)),
                    _ => None,
                })
                .collect(),
        ),
        _ => None,
    })
}

pub(super) fn lenient_object<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<BTreeMap<String, serde_json::Value>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::Object(entries)) => Some(entries.into_iter().collect()),
        _ => None,
    })
}

pub(super) fn lenient_bool<'de, D>(deserializer: D) -> std::result::Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Option::<serde_json::Value>::deserialize(deserializer)?.and_then(|value| value.as_bool()))
}

pub(super) fn lenient_bin<'de, D>(
    deserializer: D,
) -> std::result::Result<Option<BinField>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::String(path)) => Some(BinField::Path(path)),
        Some(serde_json::Value::Object(entries)) => Some(BinField::Map(
            entries
                .into_iter()
                .filter_map(|(name, path)| path.as_str().map(|path| (name, path.to_string())))
                .collect(),
        )),
        // `bin: false` / `null` legitimately mean "this package has no bins"
        _ => None,
    })
}

pub fn search_registry_at(
    registry: &str,
    query: &str,
    limit: usize,
) -> Result<Vec<PackageSearchMatch>> {
    let client = http::search_client()?;
    let registry = registry.trim_end_matches('/');
    let url = format!(
        "{registry}/-/v1/search?text={}&size={limit}&quality=0.25&popularity=0.55&maintenance=0.20",
        urlencoding::encode(query),
    );

    let response = client
        .get(url)
        .send()
        .map_err(|source| NodgetError::Http {
            context: format!("searching package registry {registry} for `{query}`"),
            source,
        })?
        .error_for_status()
        .map_err(|source| NodgetError::Http {
            context: format!("searching package registry {registry} for `{query}`"),
            source,
        })?
        .json::<SearchResponse>()
        .map_err(|source| NodgetError::Http {
            context: format!(
                "decoding package-registry search results from {registry} for `{query}`"
            ),
            source,
        })?;

    Ok(response
        .objects
        .into_iter()
        .map(|object| PackageSearchMatch {
            name: object.package.name,
            version: object.package.version,
            description: object.package.description,
            homepage: None,
            license: None,
            bins: Vec::new(),
            platforms: Vec::new(),
            requirements: Vec::new(),
            compatibility: Compatibility::unknown(
                "inspect the exact package to determine its OS, CPU, and runtime requirements",
            ),
            registry_score: Some(object.score.final_score),
        })
        .collect())
}

pub(super) fn fetch_metadata(package: &str) -> Result<PackageMetadata> {
    report::detail(format!("Fetching npm metadata for {package}"));
    let client = http::client()?;
    let encoded = encode_package_name(package);
    let url = format!("{}/{encoded}", resolution_registry()?);
    let body = client
        .get(url)
        .header("Accept", "application/vnd.npm.install-v1+json")
        .send()
        .map_err(|source| NodgetError::Http {
            context: format!("fetching npm metadata for `{package}`"),
            source,
        })?
        .error_for_status()
        .map_err(|source| NodgetError::Http {
            context: format!("fetching npm metadata for `{package}`"),
            source,
        })?
        .text()
        .map_err(|source| NodgetError::Http {
            context: format!("reading npm metadata for `{package}`"),
            source,
        })?;

    serde_json::from_str(&body).map_err(|source| NodgetError::Json {
        context: format!("decoding npm metadata for `{package}`"),
        source,
    })
}

pub(super) fn fetch_exact_version(package: &str, version: &str) -> Result<Option<PackageVersion>> {
    report::detail(format!("Fetching npm metadata for {package}@{version}"));
    let client = http::client()?;
    let encoded_package = encode_package_name(package);
    let encoded_version = urlencoding::encode(version);
    let url = format!(
        "{}/{encoded_package}/{encoded_version}",
        resolution_registry()?
    );
    let response = client.get(url).send().map_err(|source| NodgetError::Http {
        context: format!("fetching npm metadata for `{package}@{version}`"),
        source,
    })?;

    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }

    let body = response
        .error_for_status()
        .map_err(|source| NodgetError::Http {
            context: format!("fetching npm metadata for `{package}@{version}`"),
            source,
        })?
        .text()
        .map_err(|source| NodgetError::Http {
            context: format!("reading npm metadata for `{package}@{version}`"),
            source,
        })?;

    serde_json::from_str(&body)
        .map(Some)
        .map_err(|source| NodgetError::Json {
            context: format!("decoding npm metadata for `{package}@{version}`"),
            source,
        })
}

pub(crate) fn encode_package_name(package: &str) -> String {
    if package.starts_with('@') {
        package.replace('/', "%2f")
    } else {
        urlencoding::encode(package).to_string()
    }
}
