//! Public Images wire contracts independent of accounts, transport and storage.
use axum::response::IntoResponse;
use base64::{Engine, engine::general_purpose::STANDARD};
use raycast2api::{
    core::image::ImageData,
    protocol::images::wire::{GenerateRequest, ImagesResponse},
};
use serde_json::{Value, json};

#[test]
fn single_image_defaults_and_nullable_fields() {
    let mut value = json!({"model":"my-image","prompt":"  保留输入  ","n":1,"stream":false,
        "quality":"auto","size":"auto","output_format":"png","background":"auto","moderation":"auto","partial_images":0});
    for null in [false, true] {
        if null {
            for field in [
                "n",
                "stream",
                "quality",
                "size",
                "output_format",
                "background",
                "moderation",
                "partial_images",
                "response_format",
            ] {
                value[field] = Value::Null;
            }
        }
        let input = serde_json::from_value::<GenerateRequest>(value.clone())
            .unwrap()
            .parse()
            .unwrap();
        assert_eq!(input.model, "my-image");
        assert_eq!(input.prompt, "  保留输入  ");
    }
    let max = "猫".repeat(32_000);
    let input = serde_json::from_value::<GenerateRequest>(json!({"model":"m","prompt":max}))
        .unwrap()
        .parse()
        .unwrap();
    assert_eq!(input.prompt, max);
}

#[tokio::test]
async fn invalid_fields_name_the_parameter_in_an_openai_error() {
    for (field, bad) in [
        ("prompt", json!(" ")),
        ("prompt", json!("猫".repeat(32_001))),
        ("prompt", json!(1)),
        ("model", Value::Null),
        ("model", json!(["m"])),
        ("n", json!(2)),
        ("n", json!("1")),
        ("size", json!("1024x1024")),
        ("quality", json!("high")),
        ("stream", json!(true)),
        ("partial_images", json!(1)),
        ("background", json!("transparent")),
        ("moderation", json!("low")),
        ("output_format", json!("jpeg")),
        ("response_format", json!("url")),
        ("response_format", json!("b64_json")),
        ("output_compression", json!(70)),
        ("account", json!("a")),
        ("effort", json!("high")),
        ("endpoint", json!("flux")),
        ("unknown", Value::Null),
    ] {
        let mut body = json!({"model":"m","prompt":"draw"});
        body[field] = bad;
        let request = serde_json::from_value::<GenerateRequest>(body).unwrap();
        let error = request
            .parse()
            .err()
            .expect("invalid input was accepted")
            .into_response();
        assert_eq!(error.status(), axum::http::StatusCode::BAD_REQUEST);
        let bytes = axum::body::to_bytes(error.into_body(), 1024).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(value["error"]["param"], field);
        assert_eq!(value["error"]["type"], "invalid_request_error");
    }
    for missing in ["model", "prompt"] {
        let mut v = json!({"model":"m","prompt":"draw"});
        v.as_object_mut().unwrap().remove(missing);
        let error = serde_json::from_value::<GenerateRequest>(v)
            .unwrap()
            .parse()
            .err()
            .unwrap();
        assert!(
            matches!(error,raycast2api::error::GatewayError::InvalidParameter {param,..} if param == missing)
        );
    }
    for bad in [json!([]), json!("prompt"), Value::Null] {
        assert!(serde_json::from_value::<GenerateRequest>(bad).is_err());
    }
}

#[test]
fn response_is_pure_base64_with_unix_timestamp() {
    let image = ImageData {
        media_type: "image/png".into(),
        bytes: vec![0, 128, 255],
    };
    let before = raycast2api::util::unix_secs();
    let body = serde_json::to_value(ImagesResponse::from_image(before, &image)).unwrap();
    assert_eq!(body.as_object().unwrap().len(), 2);
    assert!((before..=raycast2api::util::unix_secs()).contains(&body["created"].as_u64().unwrap()));
    assert_eq!(body["data"], json!([{"b64_json":"AID/"}]));
    assert_eq!(
        STANDARD
            .decode(body["data"][0]["b64_json"].as_str().unwrap())
            .unwrap(),
        image.bytes
    );
}
