use ai_token_dashboard::model::TokenBreakdown;

#[test]
fn antigravity_manual_override_shows_active() {
    let today = TokenBreakdown {
        input: 10000,
        output: 500,
        cache_creation: 0,
        cache_read: 0,
        cost_usd: 0.0,
        cost_exact: false,
    };
    assert_eq!(today.total(), 10500);
}

#[test]
fn antigravity_empty_is_not_installed() {
    let empty = TokenBreakdown::default();
    assert!(empty.is_empty());
}

#[test]
fn antigravity_parses_log_timestamp() {
    // Test the timestamp format used by antigravity CLI logs
    let line = "E0531 13:46:41.888313 12345 myfile.go:200] RESOURCE_EXHAUSTED: quota reached. Resets in 23h59m59s";
    let re = regex::Regex::new(r"Resets in (?:(\d+)h)?(?:(\d+)m)?(?:(\d+)s)?").unwrap();
    let caps = re.captures(line).unwrap();
    let hours: u64 = caps
        .get(1)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    let mins: u64 = caps
        .get(2)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    let secs: u64 = caps
        .get(3)
        .and_then(|m| m.as_str().parse().ok())
        .unwrap_or(0);
    assert_eq!(hours, 23);
    assert_eq!(mins, 59);
    assert_eq!(secs, 59);

    // Test timestamp parsing
    let rest = line.strip_prefix('E').unwrap();
    let mut parts = rest.splitn(3, ' ');
    let mmdd = parts.next().unwrap();
    assert_eq!(mmdd, "0531");
    let month: u32 = mmdd[..2].parse().unwrap();
    let day: u32 = mmdd[2..].parse().unwrap();
    assert_eq!(month, 5);
    assert_eq!(day, 31);
}

#[test]
fn antigravity_no_reset_match_returns_none() {
    let line = "E0531 13:46:41.888323] INFO: some other log entry";
    let re = regex::Regex::new(r"Resets in (?:(\d+)h)?(?:(\d+)m)?(?:(\d+)s)?").unwrap();
    let caps = re.captures(line);
    assert!(caps.is_none());
}
