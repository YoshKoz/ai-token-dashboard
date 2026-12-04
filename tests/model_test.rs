use ai_token_dashboard::model::{AppInfo, AppStatus, Confidence, TokenBreakdown};
use chrono::Utc;

fn info_with_daily_limit(daily_limit: Option<u64>) -> AppInfo {
    AppInfo {
        id: "test",
        display_name: "Test",
        binary_path: None,
        version: None,
        hourly_limit: None,
        daily_limit,
        weekly_limit: None,
        monthly_limit: None,
        status: AppStatus::Active {
            today: Some(TokenBreakdown {
                input: 50_000_000,
                output: 0,
                cache_creation: 0,
                cache_read: 0,
                cost_usd: 0.0,
                cost_exact: false,
            }),
            month: None,
            session_util: None,
            week_util: None,
            all_utils: vec![],
            source: "test".to_string(),
            confidence: Confidence::High,
        },
        status_message: String::new(),
        last_updated: Utc::now(),
        plan: None,
        subscription_cost_eur: None,
        next_reset: None,
    }
}

#[test]
fn missing_daily_limit_does_not_invent_a_quota() {
    assert_eq!(info_with_daily_limit(None).pct_daily(), None);
}

#[test]
fn explicit_daily_limit_still_produces_a_ratio() {
    assert_eq!(
        info_with_daily_limit(Some(100_000_000)).pct_daily(),
        Some(0.5)
    );
}
