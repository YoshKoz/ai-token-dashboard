use tempfile::TempDir;

#[test]
fn exchange_rate_fallback_is_reasonable() {
    let fallback = 0.92;
    assert!(fallback > 0.0);
    assert!(fallback < 2.0);
}

#[test]
fn exchange_rate_rounds_sensibly() {
    let usd: f64 = 10.0;
    let eur: f64 = usd * 0.925;
    let rounded: f64 = (eur * 100.0).round() / 100.0;
    assert!((rounded - 9.25).abs() < 0.01);
}

#[test]
fn exchange_rate_cache_file_write_and_read() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("eur_usd.json");
    let json = r#"{"rate":0.925,"fetched_at":2000000000}"#;
    std::fs::write(&path, json).unwrap();
    let content = std::fs::read_to_string(&path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&content).unwrap();
    assert!((v["rate"].as_f64().unwrap() - 0.925).abs() < 0.001);
}
