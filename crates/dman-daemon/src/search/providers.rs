//! `providers.*`: listing, changing (applied at once and saved to
//! `config.toml`), testing, importing and exporting provider definitions.

use std::sync::Arc;

use dman_config::{Config, ConfigDoc, Secrets};
use dman_proto::search::{
    ProviderInfo, ProviderNameParams, ProviderSetParams, ProviderTestReport, ProvidersExportParams,
    ProvidersImportParams, ProvidersImported,
};
use dman_proto::{ErrorCode, RpcError};
use dman_search::{Kind, ProviderDef, ProxyUrl, Searcher, builtin_providers};
use secrecy::ExposeSecret as _;

use super::{SearchService, dto};

/// Hands the API keys referenced by Torznab providers to the searcher.
pub(super) fn apply_secrets(searcher: &Searcher, secrets: &Secrets, defs: &[ProviderDef]) {
    for d in defs {
        if let Kind::Torznab {
            api_key_ref: Some(r),
            ..
        } = &d.kind
        {
            match secrets.get(r) {
                Some(v) => searcher.set_secret(r, v.expose_secret()),
                None if d.enabled => tracing::warn!(
                    provider = %d.name,
                    "secret `{r}` (api_key_ref) is not defined in secrets.toml"
                ),
                None => {}
            }
        }
    }
}

fn is_builtin(name: &str) -> bool {
    builtin_providers()
        .iter()
        .any(|b| b.name.eq_ignore_ascii_case(name))
}

/// URL or template of a definition without userinfo, query and fragment.
fn safe_url(raw: &str) -> String {
    match url::Url::parse(raw) {
        Ok(mut u) => {
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.set_query(None);
            u.set_fragment(None);
            u.to_string()
                .replace("%7Bquery%7D", "{query}")
                .replace("%7Bcategory%7D", "{category}")
        }
        Err(_) => raw.split(['?', '#']).next().unwrap_or_default().to_owned(),
    }
}

fn info(d: &ProviderDef) -> ProviderInfo {
    let (url, api_key_ref) = match &d.kind {
        Kind::Torznab {
            url, api_key_ref, ..
        } => (url.as_str(), api_key_ref.clone()),
        Kind::Feed { url } => (url.as_str(), None),
        Kind::Html(h) => (h.search_url.as_str(), None),
        Kind::Json(j) => (j.url.as_str(), None),
    };
    ProviderInfo {
        name: d.name.clone(),
        kind: d.kind.label().to_owned(),
        enabled: d.enabled,
        order: d.order,
        timeout_secs: d.timeout_secs,
        verified: d.verified,
        builtin: is_builtin(&d.name),
        url: safe_url(url),
        description: d.description.clone(),
        rate_limit_per_min: d.rate_limit_per_min,
        max_results: d.max_results,
        api_key_ref,
        mirrors: d.mirrors.clone(),
        proxy: d.proxy.as_ref().map(ProxyUrl::redacted),
    }
}

/// An exported file is meant to be shared, so nothing that may carry a
/// credential goes with it: the proxy and the extra headers (a cookie, an auth
/// header) stay behind, and user info and credential-like query parameters of
/// the endpoint are masked. (Mirrors are bare `scheme://host[:port]`.)
fn shareable(defs: Vec<ProviderDef>) -> Vec<ProviderDef> {
    defs.into_iter()
        .map(|mut d| {
            d.proxy = None;
            d.headers.clear();
            let url = d.endpoint_template_mut();
            *url = shareable_url(url);
            d
        })
        .collect()
}

fn shareable_url(raw: &str) -> String {
    let masked = dman_config::redact_url(raw);
    if masked == raw {
        return masked;
    }
    // Re-serializing the URL percent-encodes the template placeholders.
    masked
        .replace("%7Bquery%7D", "{query}")
        .replace("%7Bcategory%7D", "{category}")
}

fn config_err(e: impl std::fmt::Display) -> RpcError {
    RpcError::new(ErrorCode::General, format!("config.toml: {e}"))
}

impl SearchService {
    fn find(&self, name: &str) -> Result<ProviderDef, RpcError> {
        self.searcher()
            .providers()
            .into_iter()
            .find(|d| d.name.eq_ignore_ascii_case(name.trim()))
            .ok_or_else(|| RpcError::new(ErrorCode::NotFound, format!("unknown provider `{name}`")))
    }

    pub(super) fn providers_list(&self) -> Vec<ProviderInfo> {
        self.searcher().providers().iter().map(info).collect()
    }

    /// Edits `config.toml` with `edit`, validates the result, saves it and
    /// applies the new provider set to the running searcher.
    async fn change_config(
        &self,
        edit: impl FnOnce(&mut ConfigDoc) -> Result<(), RpcError>,
    ) -> Result<(), RpcError> {
        let _guard = self.config_lock.lock().await;
        let mut doc = ConfigDoc::open(&self.paths).map_err(config_err)?;
        edit(&mut doc)?;
        let text = doc.to_string_lossy();
        let cfg = Config::from_toml_str(&text, doc.path()).map_err(config_err)?;
        cfg.validate()
            .map_err(|e| RpcError::invalid(e.to_string()))?;
        let defs = cfg
            .search
            .effective_providers()
            .map_err(RpcError::invalid)?;
        doc.save().map_err(config_err)?;
        match Secrets::load(&self.paths) {
            Ok(s) => apply_secrets(&self.searcher(), &s, &defs),
            Err(e) => tracing::warn!("cannot reload secrets: {e}"),
        }
        self.searcher().set_providers(defs);
        Ok(())
    }

    pub(super) async fn providers_set(
        &self,
        p: ProviderSetParams,
    ) -> Result<ProviderInfo, RpcError> {
        let def = self.find(&p.name)?;
        let mut fields = toml::Table::new();
        if let Some(v) = p.enabled {
            fields.insert("enabled".into(), v.into());
        }
        if let Some(v) = p.order {
            fields.insert("order".into(), i64::from(v).into());
        }
        if let Some(v) = p.timeout_secs {
            let v = i64::try_from(v).map_err(|_| RpcError::invalid("timeout_secs too large"))?;
            fields.insert("timeout_secs".into(), v.into());
        }
        if fields.is_empty() {
            return Err(RpcError::invalid(
                "nothing to change: give enabled, order or timeout_secs",
            ));
        }
        let name = def.name.clone();
        self.change_config(|doc| {
            doc.patch_search_provider(&name, &fields)
                .map_err(config_err)
        })
        .await?;
        Ok(info(&self.find(&name)?))
    }

    pub(super) async fn providers_test(
        &self,
        p: ProviderNameParams,
    ) -> Result<ProviderTestReport, RpcError> {
        let def = self.find(&p.name)?;
        let start = std::time::Instant::now();
        Ok(match self.searcher().test_provider(&def).await {
            Ok(r) => ProviderTestReport {
                name: def.name,
                ok: true,
                error: None,
                results: u32::try_from(r.results).unwrap_or(u32::MAX),
                sample: r.sample.map(dto),
                elapsed_ms: u64::try_from(r.elapsed.as_millis()).unwrap_or(u64::MAX),
                mirror: r.mirror,
            },
            Err(e) => ProviderTestReport {
                name: def.name,
                ok: false,
                error: Some(e.to_string()),
                results: 0,
                sample: None,
                elapsed_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
                mirror: None,
            },
        })
    }

    /// Adds or replaces custom providers from an exported file. Imported
    /// providers start disabled: nothing is requested until the user enables
    /// them.
    pub(super) async fn providers_import(
        self: &Arc<Self>,
        p: ProvidersImportParams,
    ) -> Result<ProvidersImported, RpcError> {
        let defs = dman_search::import(&p.toml).map_err(|e| RpcError::invalid(e.to_string()))?;
        if defs.is_empty() {
            return Err(RpcError::invalid(
                "the file contains no [[provider]] tables",
            ));
        }
        let mut tables = Vec::new();
        for mut d in defs {
            if is_builtin(&d.name) {
                return Err(RpcError::invalid(format!(
                    "`{}` is the name of a built-in provider; rename it before importing",
                    d.name
                )));
            }
            d.enabled = false;
            d.verified = false;
            tables.push(toml::Table::try_from(&d).map_err(|e| RpcError::invalid(e.to_string()))?);
        }
        let names: Vec<String> = tables
            .iter()
            .filter_map(|t| {
                t.get("name")
                    .and_then(toml::Value::as_str)
                    .map(str::to_owned)
            })
            .collect();
        self.change_config(|doc| {
            for t in &tables {
                doc.upsert_search_provider(t).map_err(config_err)?;
            }
            Ok(())
        })
        .await?;
        Ok(ProvidersImported { names })
    }

    /// TOML of the named providers, or of every custom provider.
    pub(super) fn providers_export(&self, p: ProvidersExportParams) -> Result<String, RpcError> {
        let all = self.searcher().providers();
        let chosen: Vec<ProviderDef> = match p.names.filter(|n| !n.is_empty()) {
            Some(names) => {
                let mut out = Vec::new();
                for n in names {
                    out.push(self.find(&n)?);
                }
                out
            }
            None => all.into_iter().filter(|d| !is_builtin(&d.name)).collect(),
        };
        Ok(dman_search::export(&shareable(chosen)))
    }

    pub(super) async fn providers_remove(&self, p: ProviderNameParams) -> Result<(), RpcError> {
        let def = self.find(&p.name)?;
        if is_builtin(&def.name) {
            return Err(RpcError::new(
                ErrorCode::Refused,
                format!(
                    "`{}` is a built-in provider and cannot be removed; disable it instead",
                    def.name
                ),
            ));
        }
        let name = def.name;
        self.change_config(|doc| {
            doc.remove_search_provider(&name)
                .map(drop)
                .map_err(config_err)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn def() -> ProviderDef {
        let mut d = builtin_providers()
            .into_iter()
            .find(|d| d.name == "Nyaa")
            .unwrap();
        d.proxy = Some(ProxyUrl::new("socks5h://alice:hunter2@127.0.0.1:9050"));
        d
    }

    #[test]
    fn info_lists_mirrors_and_hides_proxy_credentials() {
        let i = info(&def());
        assert_eq!(i.mirrors, ["https://nyaa.land"]);
        assert_eq!(i.proxy.as_deref(), Some("socks5h://***@127.0.0.1:9050"));
        let json = serde_json::to_string(&i).unwrap();
        assert!(
            !json.contains("hunter2") && !json.contains("alice"),
            "{json}"
        );
        let plain = info(&ProviderDef {
            proxy: None,
            ..def()
        });
        assert!(plain.proxy.is_none());
    }

    #[test]
    fn exports_never_carry_the_proxy() {
        let text = dman_search::export(&shareable(vec![def()]));
        assert!(text.contains("mirrors"), "{text}");
        assert!(
            !text.contains("proxy") && !text.contains("hunter2"),
            "{text}"
        );
    }

    #[test]
    fn exports_never_carry_headers_or_url_credentials() {
        let mut d = dman_search::import(
            "[[provider]]\nname = \"Private\"\nkind = \"feed\"\n\
             url = \"https://bob:pw1@tracker.example/rss?passkey=s3cret&q={query}\"\n\
             mirrors = [\"https://mirror.example\"]\n\
             headers = { Cookie = \"uid=1; pass=c00kie\" }\n",
        )
        .unwrap()
        .remove(0);
        d.enabled = true;
        let text = dman_search::export(&shareable(vec![d]));
        assert!(text.contains("https://mirror.example"), "{text}");
        for secret in ["pw1", "s3cret", "c00kie", "bob", "Cookie"] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        assert!(text.contains("q={query}"), "{text}");
        assert!(text.contains("tracker.example/rss"), "{text}");
        let back = dman_search::import(&text).unwrap();
        assert_eq!(back.len(), 1);
    }
}
