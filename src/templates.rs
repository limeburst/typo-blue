//! The minijinja templates, compiled into the binary. Templates ending in
//! `.html` or `.xml` escape what they are given.

use crate::config::Config;
use minijinja::{Environment, Value};

macro_rules! templates {
    ($($name:literal),* $(,)?) => {
        &[$(($name, include_str!(concat!("../templates/", $name)))),*]
    };
}

static TEMPLATES: &[(&str, &str)] = templates![
    "base.html",
    "macros.html",
    "error.html",
    "site/home.html",
    "site/about.html",
    "site/design.html",
    "site/signin.html",
    "site/blog_new.html",
    "site/account.html",
    "site/reauthenticate.html",
    "site/set_password.html",
    "site/change_email.html",
    "site/delete_account.html",
    "site/subscription_token.html",
    "blog/layout.html",
    "blog/home.html",
    "blog/post.html",
    "blog/subscribe.html",
    "blog/feed.xml",
    "owner/layout.html",
    "owner/posts.html",
    "owner/editor.html",
    "owner/settings.html",
    "owner/subscribers.html",
    "owner/fediverse.html",
    "owner/notifications.html",
    "owner/calendar.html",
    "owner/analytics.html",
    "admin/layout.html",
    "admin/dashboard.html",
    "admin/users.html",
    "admin/email_queue.html",
    "email/post.html",
];

pub fn environment(config: &Config) -> Environment<'static> {
    let mut env = Environment::new();
    env.set_syntax(
        minijinja::syntax::SyntaxConfig::builder()
            .trim_blocks(true)
            .lstrip_blocks(true)
            .build()
            .expect("the syntax is valid"),
    );
    for (name, source) in TEMPLATES {
        env.add_template(name, source)
            .unwrap_or_else(|error| panic!("template {name}: {error:#}"));
    }
    env.add_global("site_domain", Value::from(config.domain.clone()));
    env.add_global(
        "site_url",
        Value::from(config.site_url.as_str().trim_end_matches('/').to_owned()),
    );
    env.add_global(
        "source_url",
        Value::from("https://github.com/yangnaru/typo-blue"),
    );
    env.add_global("version", Value::from(env!("CARGO_PKG_VERSION")));
    env.add_filter("number", |value: i64| format_number(value));
    env.set_formatter(escape_formatter);
    env
}

/// Escapes as minijinja does, but leaves `/` alone: URLs read as written,
/// in pages and in the feed.
fn escape_formatter(
    out: &mut minijinja::Output,
    state: &mut minijinja::State,
    value: &Value,
) -> Result<(), minijinja::Error> {
    let plain = matches!(state.auto_escape(), minijinja::AutoEscape::Html)
        && !value.is_safe()
        && !value.is_undefined()
        && !value.is_none()
        && value.as_str().is_some();
    if !plain {
        return minijinja::escape_formatter(out, state, value);
    }
    out.write_str(&crate::text::escape_html(
        value.as_str().unwrap_or_default(),
    ))
    .map_err(|_| minijinja::Error::new(minijinja::ErrorKind::WriteFailure, "writing failed"))
}

/// 1234567 as "1,234,567", as ko-KR writes it.
pub fn format_number(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    if value < 0 { format!("-{out}") } else { out }
}

#[cfg(test)]
mod tests {
    #[test]
    fn numbers_get_separators() {
        assert_eq!(super::format_number(1_234_567), "1,234,567");
        assert_eq!(super::format_number(12), "12");
    }
}
