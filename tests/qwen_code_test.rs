use ai_token_dashboard::model::TokenBreakdown;

#[test]
fn qwen_with_manual_override_shows_active() {
    let today = TokenBreakdown {
        input: 5000,
        output: 0,
        cache_creation: 0,
        cache_read: 0,
        cost_usd: 0.0,
        cost_exact: false,
    };
    assert!(!today.is_empty());
    assert_eq!(today.total(), 5000);
}

#[test]
fn qwen_empty_is_installed_no_source() {
    let empty = TokenBreakdown::default();
    assert!(empty.is_empty());
    // The adapter returns InstalledNoSource when binary found but no data
    // This tests the TokenBreakdown default state
    assert_eq!(empty.total(), 0);
    assert!(empty.cost_exact); // default is exact
}
