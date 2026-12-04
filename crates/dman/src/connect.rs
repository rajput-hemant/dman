//! Profile resolution and daemon connections.

use dman_client::{Client, ClientError, TlsOptions};
use dman_config::expand_tilde;
use dman_config::{Config, ConfigError, DaemonTarget, Paths, Profile, Secrets};
use secrecy::SecretString;
use url::Url;

use crate::cli::Cli;
use crate::error::CliError;

/// Client name sent in `session.hello`.
pub const CLIENT_NAME: &str = concat!("dman-cli/", env!("CARGO_PKG_VERSION"));

const WS_PATH: &str = "/api/v1/ws";

/// Everything a command needs to know about the selected profile.
pub struct Ctx {
    pub paths: Paths,
    pub config: Config,
    pub name: String,
    pub profile: Profile,
    pub json: bool,
}

impl Ctx {
    /// Load and validate the configuration and select the profile.
    pub fn load(cli: &Cli) -> Result<Self, CliError> {
        Self::load_profile(cli.profile.as_deref(), cli.json)
    }

    /// Like [`Ctx::load`] with the profile name given directly.
    pub fn load_profile(profile: Option<&str>, json: bool) -> Result<Self, CliError> {
        let paths = Paths::discover()?;
        let config = Config::load(&paths)?;
        config.validate()?;
        let (name, profile) = match config.profile(profile) {
            Ok((n, p)) => (n.to_owned(), p.clone()),
            Err(ConfigError::UnknownProfile(bad)) => {
                return Err(unknown_profile(&bad, &config));
            }
            Err(e) => return Err(e.into()),
        };
        Ok(Self {
            paths,
            config,
            name,
            profile,
            json,
        })
    }

    pub fn is_local(&self) -> bool {
        matches!(self.profile.daemon, DaemonTarget::Local { .. })
    }

    /// Fail with a usage error unless the profile is local.
    pub fn require_local(&self, what: &str) -> Result<(), CliError> {
        if self.is_local() {
            Ok(())
        } else {
            Err(CliError::invalid(format!(
                "{what} only works for local profiles (profile '{}' is remote)",
                self.name
            ))
            .with_hint("pick a local profile with --profile NAME, or run it on the remote host"))
        }
    }

    /// WebSocket URL and API token of the profile's daemon.
    pub fn endpoint(&self) -> Result<(Url, SecretString), CliError> {
        self.endpoint_with(true)
    }

    /// Like [`Ctx::endpoint`]; without `create_secret` a missing local secret is an error
    /// instead of being generated (shell completion must not write files).
    pub fn endpoint_with(&self, create_secret: bool) -> Result<(Url, SecretString), CliError> {
        let mut secrets = Secrets::load(&self.paths)?;
        match &self.profile.daemon {
            DaemonTarget::Local {
                listen,
                secret_ref,
                tls,
            } => {
                let scheme = if tls.is_some() { "wss" } else { "ws" };
                let url = parse_url(&format!("{scheme}://{listen}{WS_PATH}"))?;
                let token = if create_secret {
                    secrets.ensure(secret_ref)?
                } else {
                    secrets.get(secret_ref).ok_or_else(|| {
                        CliError::new(
                            dman_proto::ErrorCode::Unauthorized,
                            format!("secret '{secret_ref}' missing in secrets.toml"),
                        )
                        .with_hint("start the daemon once (`dman daemon start`) to generate it")
                    })?
                };
                Ok((url, token))
            }
            DaemonTarget::Remote {
                url, secret_ref, ..
            } => {
                let mut url = parse_url(url)?;
                if matches!(url.path(), "" | "/") {
                    url.set_path(WS_PATH);
                }
                let token = secrets.get(secret_ref).ok_or_else(|| {
                    CliError::new(
                        dman_proto::ErrorCode::Unauthorized,
                        format!("secret '{secret_ref}' missing in secrets.toml"),
                    )
                    .with_hint(format!(
                        "add `{secret_ref} = \"<token of the remote daemon>\"` under [secrets] in {}",
                        self.paths.secrets_file().display()
                    ))
                })?;
                Ok((url, token))
            }
        }
    }

    /// TLS options for the profile's `wss://` connection: the configured CA, or
    /// `insecure_skip_verify` (warned about on every connect). A local daemon with
    /// `daemon.tls` is reached by its listen address, so its own certificate file is the
    /// trust anchor (works for a self-signed certificate whose SAN covers that address;
    /// with a public CA certificate use a remote profile with the host name instead).
    pub fn tls_options(&self) -> Result<TlsOptions, CliError> {
        match &self.profile.daemon {
            DaemonTarget::Local { tls: Some(t), .. } => TlsOptions::new()
                .with_ca_file(&t.cert_path())
                .map_err(CliError::from),
            DaemonTarget::Local { .. } => Ok(TlsOptions::new()),
            DaemonTarget::Remote {
                ca,
                insecure_skip_verify,
                ..
            } => {
                let mut o = TlsOptions::new().insecure_skip_verify(*insecure_skip_verify);
                if let Some(ca) = ca {
                    o = o.with_ca_file(&expand_tilde(ca))?;
                }
                Ok(o)
            }
        }
    }

    /// Connect to the daemon, or fail with a hint when none is running.
    pub async fn connect(&self) -> Result<Client, CliError> {
        let (url, token) = self.endpoint()?;
        Client::connect_tls(&url, token, CLIENT_NAME, &self.tls_options()?)
            .await
            .map_err(|e| self.connect_error(e, &url))
    }

    /// Whether `e` means "nothing is listening" (as opposed to a bad token, a TLS
    /// failure or a daemon that does not answer).
    pub fn is_not_running(e: &CliError) -> bool {
        e.not_running
    }

    fn connect_error(&self, e: ClientError, url: &Url) -> CliError {
        let not_running = matches!(e, ClientError::NotListening(_));
        match e {
            ClientError::NotListening(detail) if self.is_local() => {
                tracing::debug!("connect failed: {detail}");
                let mut err = CliError::unreachable("daemon not running")
                    .with_hint("run `dman daemon start`");
                err.not_running = not_running;
                err
            }
            // Something answered at the local address but the connection still
            // failed (TLS, timeout): a daemon may be running, so say why instead of
            // claiming none is.
            ClientError::Connect(detail) if self.is_local() => CliError::unreachable(format!(
                "cannot connect to the local daemon at {url}: {detail}"
            ))
            .with_hint(format!(
                "check `daemon.listen` and `daemon.tls` of profile '{}' (`dman config show`) \
                 and the log at {}",
                self.name,
                self.paths.log_file().display()
            )),
            ClientError::NotListening(detail) | ClientError::Connect(detail) => {
                let mut err = CliError::unreachable(format!(
                    "cannot connect to daemon at {url}: {detail}"
                ))
                .with_hint(format!(
                    "check the URL of profile '{}' (`dman config get profiles.{}.daemon.url`) \
                             and that the remote daemon is running",
                    self.name, self.name
                ));
                err.not_running = not_running;
                err
            }
            other => other.into(),
        }
    }
}

fn parse_url(s: &str) -> Result<Url, CliError> {
    Url::parse(s).map_err(|e| {
        CliError::invalid(format!("invalid daemon URL '{s}': {e}"))
            .with_hint("fix the profile's URL with `dman config edit`, e.g. wss://host:6810")
    })
}

/// The error for a profile name that is not in the config, with the profiles
/// that exist and the closest spelling.
fn unknown_profile(bad: &str, config: &Config) -> CliError {
    let names: Vec<&str> = config.profiles.keys().map(String::as_str).collect();
    let close = crate::suggest::closest(bad, names.iter().copied(), 3);
    let hint = crate::suggest::did_you_mean(&close)
        .map(|d| format!("{d} Profiles: {}", names.join(", ")))
        .unwrap_or_else(|| format!("profiles in config.toml: {}", names.join(", ")));
    CliError::invalid(format!("unknown profile `{bad}`")).with_hint(hint)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(daemon: DaemonTarget) -> (Ctx, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let profile = Profile {
            daemon,
            ..Profile::default()
        };
        let ctx = Ctx {
            paths: Paths::with_root(dir.path()),
            config: Config::default(),
            name: "work".into(),
            profile,
            json: false,
        };
        (ctx, dir)
    }

    fn remote(ca: Option<&str>, insecure: bool) -> DaemonTarget {
        DaemonTarget::Remote {
            url: "wss://nas.example:6810".into(),
            secret_ref: "work".into(),
            ca: ca.map(str::to_owned),
            insecure_skip_verify: insecure,
        }
    }

    #[test]
    fn only_a_refused_connection_means_not_running() {
        let (c, _d) = ctx(Profile::default().daemon);
        let url = Url::parse("wss://127.0.0.1:6801/api/v1/ws").unwrap();
        let refused = c.connect_error(ClientError::NotListening("refused".into()), &url);
        assert!(Ctx::is_not_running(&refused));
        assert_eq!(refused.message, "daemon not running");
        let tls = c.connect_error(
            ClientError::Connect("certificate not trusted: NotValidForName".into()),
            &url,
        );
        assert!(
            !Ctx::is_not_running(&tls),
            "a TLS failure must not spawn a daemon"
        );
        assert!(
            tls.message.contains("certificate not trusted"),
            "{}",
            tls.message
        );
        assert_eq!(tls.exit, 3);
        let timeout: CliError = ClientError::Timeout.into();
        assert!(!Ctx::is_not_running(&timeout));
    }

    #[test]
    fn remote_profile_options() {
        let (c, _d) = ctx(remote(None, true));
        assert!(c.tls_options().is_ok());
        let (c, _d) = ctx(remote(Some("/nonexistent/ca.pem"), false));
        assert!(c.tls_options().is_err(), "a missing CA file is an error");
    }

    #[test]
    fn remote_endpoint_defaults_ws_path_and_needs_secret() {
        let (c, d) = ctx(remote(None, false));
        assert_eq!(c.endpoint().err().unwrap().exit, 4);
        std::fs::write(d.path().join("secrets.toml"), "[secrets]\nwork = \"tok\"\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(
                d.path().join("secrets.toml"),
                std::fs::Permissions::from_mode(0o600),
            )
            .unwrap();
        }
        let (url, _) = c.endpoint().unwrap();
        assert_eq!(url.as_str(), "wss://nas.example:6810/api/v1/ws");
    }

    #[test]
    fn unknown_profile_suggests_names() {
        let mut config = Config::default();
        config.profiles.insert("work".into(), Profile::default());
        let e = unknown_profile("wrok", &config);
        assert_eq!(e.exit, 2);
        let hint = e.hint.unwrap();
        assert!(hint.contains("did you mean `work`?"), "{hint}");
        assert!(hint.contains("local"), "{hint}");
        let e = unknown_profile("zzzzzz", &config);
        assert!(e.hint.unwrap().starts_with("profiles in config.toml"));
    }

    #[test]
    fn bad_url_is_usage_error() {
        assert_eq!(parse_url("not a url").unwrap_err().exit, 2);
    }
}
