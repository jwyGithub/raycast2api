use crate::protocol::constants::MAX_IMAGE_PROMPT_CHARS;

use super::wire::GenerateRequest;
use crate::{core::image::ImagePrompt, error::GatewayError};
use serde_json::Value;

fn invalid(param: &str, message: &str) -> GatewayError {
    GatewayError::InvalidParameter {
        param: param.into(),
        message: message.into(),
    }
}

fn required_string(field: Value, name: &str) -> Result<String, GatewayError> {
    match field {
        Value::String(value) if !value.trim().is_empty() => Ok(value),
        _ => Err(invalid(
            name,
            &format!("'{name}' must be a non-empty string."),
        )),
    }
}

impl GenerateRequest {
    pub fn parse(self) -> Result<ImagePrompt, GatewayError> {
        let model = required_string(self.model, "model")?;
        let prompt = required_string(self.prompt, "prompt")?;
        if prompt.chars().count() > MAX_IMAGE_PROMPT_CHARS {
            return Err(invalid(
                "prompt",
                &format!("The prompt exceeds {MAX_IMAGE_PROMPT_CHARS} characters."),
            ));
        }
        for (name, value) in self.options {
            let (valid, expected) = match name.as_str() {
                "n" => (value.as_u64() == Some(1), "1"),
                "stream" => (value.as_bool() == Some(false), "false"),
                "partial_images" => (value.as_u64() == Some(0), "0"),
                "size" | "quality" | "background" | "moderation" => {
                    (value.as_str() == Some("auto"), "'auto'")
                }
                "output_format" => (value.as_str() == Some("png"), "'png'"),
                // The OpenAI schema permits null for these optional settings.
                "response_format" | "output_compression" | "complexity" | "frame_count"
                | "frame_duration_ms" | "safety_identifier" | "style" | "svg"
                    if value.is_null() =>
                {
                    continue;
                }
                _ => return Err(invalid(&name, &format!("Unsupported parameter '{name}'."))),
            };
            if !valid && !value.is_null() {
                return Err(invalid(
                    &name,
                    &format!("'{name}' must be {expected} on this image backend."),
                ));
            }
        }
        Ok(ImagePrompt {
            model,
            prompt,
            reference_images: Vec::new(),
        })
    }
}
