//! Validation of the domains, route hostnames and route paths.

use crate::hostname;

const MAX_PATH_LENGTH: usize = 256;

/// Normalizes a domain to lowercase and checks it: ASCII labels `[a-z0-9-]`
/// of 1 to 63 characters without a hyphen at either end, at most 253
/// characters, at least two labels, neither an IP address nor a wildcard.
pub(crate) fn valid_domain(name: &str) -> Result<String, &'static str> {
    normalized(name).ok_or("Enter a domain such as example.com")
}

/// Checks a route hostname with the domain rule; the controller's own domain
/// is never served by a route.
pub(crate) fn valid_hostname(
    name: &str,
    controller_domain: Option<&str>,
) -> Result<String, &'static str> {
    let name = normalized(name).ok_or("Enter a hostname such as app.example.com")?;
    if controller_domain.is_some_and(|domain| domain.eq_ignore_ascii_case(&name)) {
        return Err("This hostname belongs to the controller");
    }
    Ok(name)
}

/// Checks a route path: it starts with `/`, has at most 256 characters from
/// `[A-Za-z0-9._~/-]` and no empty, `.` or `..` segment. An empty path is
/// `/`. A trailing `/` is dropped, so that `/api/` and `/api` are one route:
/// the Ingress prefix matches whole segments, and serves `/api`, `/api/` and
/// `/api/x` either way.
pub(crate) fn valid_path(path: &str) -> Result<String, &'static str> {
    if path.is_empty() || path == "/" {
        return Ok("/".to_owned());
    }
    let trimmed = path.strip_suffix('/').unwrap_or(path);
    let valid = trimmed.starts_with('/')
        && path.len() <= MAX_PATH_LENGTH
        && trimmed
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._~/-".contains(&byte))
        && !trimmed
            .split('/')
            .skip(1)
            .any(|segment| segment.is_empty() || segment == "." || segment == "..");
    if valid {
        Ok(trimmed.to_owned())
    } else {
        Err("Enter a path such as /api")
    }
}

/// Whether `hostname` is a strict subdomain of `domain`, one or more labels
/// deep. Both are expected normalized.
pub(crate) fn is_within(hostname: &str, domain: &str) -> bool {
    hostname
        .strip_suffix(domain)
        .and_then(|prefix| prefix.strip_suffix('.'))
        .is_some_and(|prefix| !prefix.is_empty())
}

fn normalized(name: &str) -> Option<String> {
    let name = name.to_ascii_lowercase();
    let top = name.rsplit('.').next()?;
    let valid = hostname::is_valid(&name)
        && name.contains('.')
        && !top.bytes().all(|byte| byte.is_ascii_digit());
    valid.then_some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn domain_is_lowercased() {
        assert_eq!(valid_domain("Example.COM"), Ok("example.com".to_owned()));
        assert_eq!(
            valid_domain("a-1.b.example.com"),
            Ok("a-1.b.example.com".to_owned())
        );
    }

    #[test]
    fn domain_rejects_single_labels_wildcards_ips_and_bad_labels() {
        let long_label = format!("{}.com", "a".repeat(64));
        let long_name = format!("{}.com", vec!["a".repeat(62); 4].join("."));
        assert_eq!(long_name.len(), 255);
        let too_long = &long_name[2..];
        assert_eq!(too_long.len(), 253);
        assert!(valid_domain(too_long).is_ok());
        let too_long = &long_name[1..];
        assert_eq!(too_long.len(), 254);
        for name in [
            "localhost",
            "*.example.com",
            "1.2.3.4",
            "-a.example.com",
            "a-.example.com",
            "a_b.example.com",
            "a..example.com",
            ".example.com",
            "example.com.",
            "exämple.com",
            "",
            "2001:db8::1",
            long_label.as_str(),
            too_long,
        ] {
            assert_eq!(
                valid_domain(name),
                Err("Enter a domain such as example.com"),
                "{name}"
            );
        }
        assert!(valid_domain(&format!("{}.com", "a".repeat(63))).is_ok());
    }

    #[test]
    fn hostname_cannot_be_the_controller_domain() {
        assert_eq!(
            valid_hostname("dash.example.com", Some("dash.example.com")),
            Err("This hostname belongs to the controller")
        );
        assert_eq!(
            valid_hostname("Dash.Example.com", Some("dash.example.com")),
            Err("This hostname belongs to the controller")
        );
        assert_eq!(
            valid_hostname("App.example.com", Some("dash.example.com")),
            Ok("app.example.com".to_owned())
        );
        assert_eq!(
            valid_hostname("app.example.com", None),
            Ok("app.example.com".to_owned())
        );
        assert_eq!(
            valid_hostname("*.example.com", None),
            Err("Enter a hostname such as app.example.com")
        );
    }

    #[test]
    fn path_defaults_to_root_and_rejects_unsafe_characters() {
        assert_eq!(valid_path(""), Ok("/".to_owned()));
        assert_eq!(valid_path("/"), Ok("/".to_owned()));
        assert_eq!(
            valid_path("/api/v1.2/a_b-c~d"),
            Ok("/api/v1.2/a_b-c~d".to_owned())
        );
        assert!(valid_path(&format!("/{}", "a".repeat(255))).is_ok());
        assert_eq!(valid_path("/api/"), Ok("/api".to_owned()));
        assert_eq!(valid_path("/api/v1/"), Ok("/api/v1".to_owned()));
        for path in [
            "api",
            "//",
            "//api",
            "/api//v1",
            "/api//",
            "/a b",
            "/%2e",
            "/a?b",
            "/a#b",
            "/a/../b",
            "/.",
            "/é",
            &format!("/{}", "a".repeat(256)),
        ] {
            assert_eq!(valid_path(path), Err("Enter a path such as /api"), "{path}");
        }
    }

    #[test]
    fn within_means_a_strict_subdomain() {
        assert!(is_within("api.example.com", "example.com"));
        assert!(is_within("a.b.example.com", "example.com"));
        assert!(!is_within("example.com", "example.com"));
        assert!(!is_within("badexample.com", "example.com"));
        assert!(!is_within(".example.com", "example.com"));
        assert!(!is_within("example.com", "api.example.com"));
    }
}
