//! Read the candidate digest from either review command.
pub fn digest(report: &str) -> &str {
    report
        .lines()
        .find_map(|line| line.strip_prefix("candidate sha256 "))
        .expect("missing candidate digest")
}
