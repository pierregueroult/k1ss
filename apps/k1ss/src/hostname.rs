pub(crate) fn is_valid(name: &str) -> bool {
    name.len() <= 253
        && name.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        })
}

#[cfg(test)]
mod tests {
    use super::is_valid;

    #[test]
    fn hostname_rules_match_enrollment() {
        assert!(is_valid("a-b.example"));
        assert!(!is_valid("-a.example"));
        assert!(!is_valid("a-.example"));
        assert!(!is_valid("a_b.example"));
        assert!(!is_valid("a..example"));
        assert!(!is_valid(&format!("{}.example", "a".repeat(64))));
        assert!(is_valid(&format!("{}.example", "a".repeat(63))));
        assert!(!is_valid(&format!(
            "{}.com",
            vec!["a".repeat(63); 4].join(".")
        )));
    }
}
