#[test]
fn ollama_parse_tags_response() {
    let json = r#"{"models":[{"name":"llama3.2:latest","model":"llama3.2:latest"},{"name":"nomic-embed-text:latest","model":"nomic-embed-text:latest"}]}"#;
    #[derive(serde::Deserialize)]
    struct TagsResponse {
        models: Vec<OllamaModel>,
    }
    #[derive(serde::Deserialize)]
    struct OllamaModel {
        name: Option<String>,
        #[allow(dead_code)]
        model: Option<String>,
    }
    let resp: TagsResponse = serde_json::from_str(json).unwrap();
    assert_eq!(resp.models.len(), 2);
    assert_eq!(resp.models[0].name.as_deref(), Some("llama3.2:latest"));
}

#[test]
fn ollama_parse_ps_response() {
    let json = r#"{"models":[{"name":"llama3.2:latest","model":"llama3.2:latest"}]}"#;
    #[derive(serde::Deserialize)]
    struct PsResponse {
        models: Vec<OllamaModel>,
    }
    #[derive(serde::Deserialize)]
    struct OllamaModel {
        #[allow(dead_code)]
        name: Option<String>,
    }
    let resp: PsResponse = serde_json::from_str(json).unwrap();
    assert_eq!(resp.models.len(), 1);
}

#[test]
fn ollama_empty_models() {
    let json = r#"{"models":[]}"#;
    #[derive(serde::Deserialize)]
    struct TagsResponse {
        models: Vec<serde_json::Value>,
    }
    let resp: TagsResponse = serde_json::from_str(json).unwrap();
    assert!(resp.models.is_empty());
}
