use anyhow::{bail, Context, Result};
use serde_json::Value;
use std::time::Duration;

const OPENCODE_MODELS_URL: &str = "https://opencode.ai/inference/v1/models";
const OPENCODE_GO_MODELS_URL: &str = "https://opencode.ai/inference/go/v1/models";

#[derive(Debug, Clone, PartialEq)]
pub struct ModelOffer {
    pub provider: &'static str,
    pub id: String,
    pub name: String,
    pub model_type: Option<String>,
    pub context: Option<u64>,
    pub output_limit: Option<u64>,
    pub cost: Value,
    pub go_monthly_usage: Option<Value>,
}

/// Fetch the current public OpenCode Models and OpenCode Go catalogs.
pub async fn fetch_model_catalog() -> Result<Vec<ModelOffer>> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .user_agent("ai-token-dashboard")
        .build()
        .context("building model catalog client")?;

    let (opencode, go) = tokio::try_join!(
        fetch_provider_models(&client, OPENCODE_MODELS_URL, "OpenCode Models"),
        fetch_provider_models(&client, OPENCODE_GO_MODELS_URL, "OpenCode Go"),
    )?;
    let mut models = opencode;
    models.extend(go);
    models.sort_by(|a, b| (a.provider, &a.id).cmp(&(b.provider, &b.id)));
    Ok(models)
}

async fn fetch_provider_models(
    client: &reqwest::Client,
    endpoint: &str,
    provider: &'static str,
) -> Result<Vec<ModelOffer>> {
    let response = client
        .get(endpoint)
        .send()
        .await
        .with_context(|| format!("requesting {provider} model catalog"))?;
    let status = response.status();
    if !status.is_success() {
        bail!("{provider} model catalog returned HTTP {}", status.as_u16());
    }
    let body = response
        .json::<Value>()
        .await
        .with_context(|| format!("parsing {provider} model catalog response"))?;
    parse_model_response(body, provider)
}

fn parse_model_response(body: Value, provider: &'static str) -> Result<Vec<ModelOffer>> {
    let rows = body
        .get("data")
        .and_then(Value::as_array)
        .with_context(|| format!("{provider} model catalog is missing its data list"))?;
    let mut models = Vec::with_capacity(rows.len());

    for row in rows {
        let Some(id) = row
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let name = row
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .unwrap_or(id);
        let limit = row.get("limit");
        models.push(ModelOffer {
            provider,
            id: id.to_string(),
            name: name.to_string(),
            model_type: row.get("type").and_then(Value::as_str).map(str::to_string),
            context: limit
                .and_then(|limit| limit.get("context"))
                .and_then(Value::as_u64),
            output_limit: limit
                .and_then(|limit| limit.get("output"))
                .and_then(Value::as_u64),
            cost: row.get("cost").cloned().unwrap_or(Value::Null),
            go_monthly_usage: row
                .pointer("/go/monthly_usage")
                .filter(|usage| usage.is_object())
                .cloned(),
        });
    }

    if models.is_empty() {
        bail!("{provider} model catalog contained no model entries");
    }
    Ok(models)
}

/// Render all model offers with current token/media prices and Go usage caps.
pub fn render_model_catalog(models: &[ModelOffer]) -> String {
    let mut output = String::new();
    let opencode_count = models
        .iter()
        .filter(|model| model.provider == "OpenCode Models")
        .count();
    let go_count = models
        .iter()
        .filter(|model| model.provider == "OpenCode Go")
        .count();

    output.push_str(&format!(
        "OpenCode model catalog · {opencode_count} OpenCode Models · {go_count} OpenCode Go
"
    ));
    output.push_str("Rates are current catalog values: token prices per 1M tokens unless a unit is shown; Go values are monthly usage caps.

");

    let mut provider = None;
    for model in models {
        if provider != Some(model.provider) {
            if provider.is_some() {
                output.push(char::from(10));
            }
            output.push_str(model.provider);
            output.push(char::from(10));
            output.push_str(&"─".repeat(model.provider.len()));
            output.push(char::from(10));
            provider = Some(model.provider);
        }
        let context = model
            .context
            .map(format_count)
            .map(|count| format!("{count} context"))
            .unwrap_or_else(|| "context unavailable".to_string());
        let output_limit = model
            .output_limit
            .map(format_count)
            .map(|count| format!("{count} max output"))
            .unwrap_or_else(|| "output limit unavailable".to_string());
        let model_type = model.model_type.as_deref().unwrap_or("model");
        output.push_str(&format!(
            "{} · {} ({}) · {} · {}
  Prices: {}
",
            model.name,
            model.id,
            model_type,
            context,
            output_limit,
            format_cost(&model.cost),
        ));
        if let Some(usage) = &model.go_monthly_usage {
            output.push_str(&format!(
                "  Go monthly usage: {}
",
                format_go_usage(usage)
            ));
        }
    }
    output
}

fn format_count(value: u64) -> String {
    let value = value.to_string();
    let mut formatted = String::with_capacity(value.len() + value.len() / 3);
    for (index, character) in value.chars().enumerate() {
        if index > 0 && (value.len() - index).is_multiple_of(3) {
            formatted.push(',');
        }
        formatted.push(character);
    }
    formatted
}

fn format_cost(cost: &Value) -> String {
    let mut rates = Vec::new();
    let mut base_prices = Vec::new();

    for modality in ["text", "audio", "image", "video"] {
        for operation in ["input", "output"] {
            if let Some(rate) = cost.get(modality).and_then(|value| value.get(operation)) {
                append_operation_cost(modality, operation, rate, &mut rates, &mut base_prices);
            }
        }
    }

    if !base_prices.is_empty() && base_prices.iter().all(|price| *price == 0.0) {
        return "Free".to_string();
    }
    if rates.is_empty() {
        return "rates unavailable".to_string();
    }
    append_multipliers(cost, &mut rates);
    rates.join("; ")
}

fn append_operation_cost(
    modality: &str,
    operation: &str,
    rate: &Value,
    rates: &mut Vec<String>,
    prices: &mut Vec<f64>,
) {
    let unit = rate.get("unit").and_then(Value::as_str);
    if let Some(price) = rate.get("price").and_then(Value::as_f64) {
        prices.push(price);
        rates.push(format!(
            "{modality} {operation} {}",
            format_rate(price, unit)
        ));
    }
    if operation == "input" {
        if let Some(cache) = rate.get("cache") {
            append_cache_rates(&format!("{modality} cache"), cache, unit, rates, prices);
        }
    }
    append_overrides(modality, operation, rate, unit, rates, prices);
}

fn append_cache_rates(
    label: &str,
    cache: &Value,
    unit: Option<&str>,
    rates: &mut Vec<String>,
    prices: &mut Vec<f64>,
) {
    for kind in ["read", "write"] {
        if let Some(value) = cache.get(kind) {
            if let Some(formatted) = format_rate_value(value, unit, prices) {
                rates.push(format!("{label} {kind} {formatted}"));
            }
        }
    }
}

fn append_overrides(
    modality: &str,
    operation: &str,
    rate: &Value,
    unit: Option<&str>,
    rates: &mut Vec<String>,
    prices: &mut Vec<f64>,
) {
    let Some(overrides) = rate.get("overrides").and_then(Value::as_array) else {
        return;
    };
    for override_rate in overrides {
        let mut details = Vec::new();
        if let Some(price) = override_rate.get("price").and_then(Value::as_f64) {
            prices.push(price);
            details.push(format_rate(price, unit));
        }
        if let Some(cache) = override_rate.get("cache") {
            details.extend(cache_rate_details(cache, unit, prices));
        }
        if !details.is_empty() {
            let when = override_rate
                .get("when")
                .map(compact_json)
                .unwrap_or_else(|| "condition unavailable".to_string());
            rates.push(format!(
                "{modality} {operation} override {} when {when}",
                details.join(", ")
            ));
        }
    }
}

fn cache_rate_details(cache: &Value, unit: Option<&str>, prices: &mut Vec<f64>) -> Vec<String> {
    ["read", "write"]
        .into_iter()
        .filter_map(|kind| {
            let value = cache.get(kind)?;
            let formatted = format_rate_value(value, unit, prices)?;
            Some(format!("cache {kind} {formatted}"))
        })
        .collect()
}

fn format_rate_value(value: &Value, unit: Option<&str>, prices: &mut Vec<f64>) -> Option<String> {
    if let Some(price) = value.as_f64() {
        prices.push(price);
        return Some(format_rate(price, unit));
    }
    let values = value.as_object()?;
    let formatted = values
        .iter()
        .filter_map(|(label, value)| {
            let price = value.as_f64()?;
            prices.push(price);
            Some(format!("{label} {}", format_rate(price, unit)))
        })
        .collect::<Vec<_>>();
    (!formatted.is_empty()).then(|| formatted.join(", "))
}

fn append_multipliers(cost: &Value, rates: &mut Vec<String>) {
    if let Some(multipliers) = cost.get("multipliers").and_then(Value::as_array) {
        for multiplier in multipliers {
            let factor = multiplier
                .get("factor")
                .map(compact_json)
                .unwrap_or_else(|| "unknown factor".to_string());
            let when = multiplier
                .get("when")
                .map(compact_json)
                .unwrap_or_else(|| "condition unavailable".to_string());
            rates.push(format!("multiplier {factor} when {when}"));
        }
    }
}

fn compact_json(value: &Value) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "condition unavailable".to_string())
}

fn format_rate(price: f64, unit: Option<&str>) -> String {
    let mut amount = format!("{price:.4}");
    while amount.contains('.') && amount.ends_with('0') {
        amount.pop();
    }
    if amount.ends_with('.') {
        amount.pop();
    }
    match unit {
        Some(unit) => format!("${amount}/{unit}"),
        None => format!("${amount}/1M tokens"),
    }
}

fn format_go_usage(usage: &Value) -> String {
    [
        ("go", "Go"),
        ("go-plus", "Go Plus"),
        ("go-teams", "Go Teams"),
    ]
    .into_iter()
    .filter_map(|(key, label)| {
        let value = usage.get(key)?.as_f64()?;
        Some(format!("{label} ${value:.2}"))
    })
    .collect::<Vec<_>>()
    .join(" · ")
}

#[cfg(test)]
mod tests {
    use super::{format_cost, format_go_usage, parse_model_response, render_model_catalog};
    use serde_json::json;

    #[test]
    fn parses_current_text_prices_and_go_teams_limits() {
        let models = parse_model_response(
            json!({
                "data": [{
                    "id": "sample-model",
                    "name": "Sample Model",
                    "type": "chat",
                    "limit": {"context": 131072, "output": 8192},
                    "cost": {"text": {
                        "input": {"price": 1.25, "cache": {"read": 0.25, "write": 0.5}},
                        "output": {"price": 4.0}
                    }},
                    "go": {"monthly_usage": {"go": 15, "go-plus": 60, "go-teams": 20}}
                }]
            }),
            "OpenCode Go",
        )
        .unwrap();

        assert_eq!(models[0].id, "sample-model");
        assert_eq!(models[0].context, Some(131072));
        assert_eq!(models[0].output_limit, Some(8192));
        assert_eq!(
            format_cost(&models[0].cost),
            "text input $1.25/1M tokens; text cache read $0.25/1M tokens; text cache write $0.5/1M tokens; text output $4/1M tokens"
        );
        assert_eq!(
            format_go_usage(models[0].go_monthly_usage.as_ref().unwrap()),
            "Go $15.00 · Go Plus $60.00 · Go Teams $20.00"
        );
        let output = render_model_catalog(&models);
        assert!(output.contains("sample-model"));
        assert!(output.contains("Go Teams $20.00"));
    }

    #[test]
    fn formats_media_units_and_free_prices() {
        let media_cost = json!({
            "image": {
                "input": {"unit": "image", "price": 0.01},
                "output": {"unit": "image", "price": 0.04, "overrides": [{"price": 0.08}]}
            },
            "multipliers": [{"factor": 2}]
        });
        let text = format_cost(&media_cost);
        assert!(text.contains("image input $0.01/image"));
        assert!(text.contains("image output override $0.08/image"));
        assert!(text.contains("multiplier 2"));
        assert_eq!(
            format_cost(&json!({"text": {"input": {"price": 0}, "output": {"price": 0}}})),
            "Free"
        );
    }

    #[test]
    fn formats_cache_write_duration_rates() {
        let cost = json!({
            "text": {"input": {"price": 0.1, "cache": {"write": {"30m": 0.25, "12h": 0.5}}}}
        });

        assert_eq!(
            format_cost(&cost),
            "text input $0.1/1M tokens; text cache write 12h $0.5/1M tokens, 30m $0.25/1M tokens"
        );
    }

    #[test]
    fn rejects_missing_or_empty_catalogs() {
        assert!(parse_model_response(json!({"models": []}), "OpenCode Models").is_err());
        assert!(parse_model_response(json!({"data": []}), "OpenCode Models").is_err());
    }
}
