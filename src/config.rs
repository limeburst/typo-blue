//! How the server is set up: environment variables, read once at start-up.
//!
//! The names are the ones the Next.js app used, so a server's existing
//! `.env` keeps working. The `NEXT_PUBLIC_` ones are no longer compiled into
//! anything; they are read at run time like the rest, and each has a plainer
//! name that is preferred when set.

use anyhow::{Context as _, anyhow};
use std::env;
use url::Url;

#[derive(Clone, Debug)]
pub struct Config {
    /// Where the site is, such as `https://typo.blue`, with no trailing slash
    /// when written out by [`Config::url`].
    pub site_url: Url,
    /// The host blogs' fediverse handles and ActivityPub IRIs are on, such as
    /// `typo.blue`.
    pub domain: String,
    /// Where uploaded images are served from, such as `https://r2.typo.blue`.
    pub r2_public_url: String,
    pub r2: Option<R2Config>,
    pub mail: Option<MailConfig>,
    pub database_url: String,
    pub listen: String,
    /// The `Domain` of the session cookie, when it is shared with
    /// subdomains.
    pub session_cookie_domain: Option<String>,
    /// Whether cookies are `Secure`; true unless the site is served over
    /// plain HTTP, as in development.
    pub secure_cookies: bool,
    /// Lets the HTTP client reach private networks, for development against
    /// fediverse servers on a local network.
    pub allow_private_network: bool,
}

#[derive(Clone, Debug)]
pub struct R2Config {
    pub endpoint: Url,
    pub bucket: String,
    pub access_key_id: String,
    pub secret_access_key: String,
}

#[derive(Clone, Debug)]
pub struct MailConfig {
    /// `Name <address>` or an address alone, on a domain onboarded to
    /// Cloudflare Email Service.
    pub from: String,
    pub account_id: String,
    /// An API token with Email Sending Write.
    pub api_token: String,
    /// Cloudflare's API: `https://api.cloudflare.com/client/v4` unless set.
    pub api_url: String,
}

fn var(names: &[&str]) -> Option<String> {
    names
        .iter()
        .find_map(|name| env::var(name).ok().filter(|value| !value.is_empty()))
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        let site_url: Url = var(&["SITE_URL", "NEXT_PUBLIC_URL"])
            .ok_or_else(|| anyhow!("set SITE_URL (or NEXT_PUBLIC_URL) to where the site is"))?
            .parse()
            .context("SITE_URL is not a URL")?;
        let domain = var(&["SITE_DOMAIN", "NEXT_PUBLIC_DOMAIN"])
            .or_else(|| site_url.host_str().map(str::to_owned))
            .ok_or_else(|| anyhow!("set SITE_DOMAIN (or NEXT_PUBLIC_DOMAIN)"))?;
        let r2_public_url = var(&["R2_PUBLIC_URL", "NEXT_PUBLIC_R2_PUBLIC_URL"])
            .unwrap_or_default()
            .trim_end_matches('/')
            .to_owned();
        let r2 = match (
            var(&["R2_ENDPOINT_URL"]),
            var(&["R2_BUCKET_NAME"]),
            var(&["R2_ACCESS_KEY_ID"]),
            var(&["R2_SECRET_ACCESS_KEY"]),
        ) {
            (Some(endpoint), Some(bucket), Some(access_key_id), Some(secret_access_key)) => {
                Some(R2Config {
                    endpoint: endpoint.parse().context("R2_ENDPOINT_URL is not a URL")?,
                    bucket,
                    access_key_id,
                    secret_access_key,
                })
            }
            _ => None,
        };
        let mail = match (
            var(&["EMAIL_FROM"]),
            var(&["CLOUDFLARE_ACCOUNT_ID"]),
            var(&["CLOUDFLARE_EMAIL_API_TOKEN"]),
        ) {
            (Some(from), Some(account_id), Some(api_token)) => Some(MailConfig {
                from,
                account_id,
                api_token,
                api_url: var(&["CLOUDFLARE_API_URL"])
                    .unwrap_or_else(|| "https://api.cloudflare.com/client/v4".to_owned()),
            }),
            _ => None,
        };
        let database_url = var(&["DATABASE_URL"]).ok_or_else(|| anyhow!("set DATABASE_URL"))?;
        let listen = var(&["LISTEN"]).unwrap_or_else(|| {
            let host = var(&["HOSTNAME"]).unwrap_or_else(|| "127.0.0.1".to_owned());
            let port = var(&["PORT"]).unwrap_or_else(|| "3000".to_owned());
            format!("{host}:{port}")
        });
        Ok(Self {
            secure_cookies: site_url.scheme() == "https",
            site_url,
            domain,
            r2_public_url,
            r2,
            mail,
            database_url,
            listen,
            session_cookie_domain: var(&["SESSION_COOKIE_DOMAIN"]),
            allow_private_network: var(&["ALLOW_PRIVATE_NETWORK"])
                .is_some_and(|v| v == "1" || v == "true"),
        })
    }

    /// The site's URL for `path`, which starts with `/`.
    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.site_url.as_str().trim_end_matches('/'))
    }

    /// The origin every ActivityPub IRI is on.
    pub fn federation_origin(&self) -> Url {
        Url::parse(&format!("https://{}", self.domain)).expect("a domain makes an origin")
    }

    pub fn image_url(&self, key: &str) -> String {
        format!("{}/{key}", self.r2_public_url)
    }
}
