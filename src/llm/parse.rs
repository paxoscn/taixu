use serde_json::Value;

/// Best-effort extraction of a JSON value from model output.
///
/// Tries the whole string, a fenced code block, and finally a balanced
/// `{...}` / `[...]` scan that respects strings and escapes.
pub(crate) fn extract_json(text: &str) -> Option<Value> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Ok(value) = serde_json::from_str(trimmed) {
        return Some(value);
    }
    if let Some(block) = fenced_block(trimmed) {
        if let Ok(value) = serde_json::from_str(block.trim()) {
            return Some(value);
        }
    }
    balanced_json(trimmed).and_then(|slice| serde_json::from_str(slice).ok())
}

fn fenced_block(text: &str) -> Option<&str> {
    let start = text.find("```")?;
    let after = &text[start + 3..];
    let after = after.strip_prefix("json").unwrap_or(after);
    let body_start = after.find('\n').map_or(0, |index| index + 1);
    let body = &after[body_start..];
    let end = body.find("```")?;
    Some(&body[..end])
}

fn balanced_json(text: &str) -> Option<&str> {
    let start = text
        .char_indices()
        .find(|(_, character)| *character == '{' || *character == '[')?
        .0;
    let bytes = text.as_bytes();
    let open = bytes[start];
    let close = if open == b'{' { b'}' } else { b']' };
    let mut depth = 0i32;
    let mut in_string = false;
    let mut escaped = false;
    for (index, byte) in bytes.iter().enumerate().skip(start) {
        let byte = *byte;
        if in_string {
            if escaped {
                escaped = false;
            } else if byte == b'\\' {
                escaped = true;
            } else if byte == b'"' {
                in_string = false;
            }
            continue;
        }
        match byte {
            b'"' => in_string = true,
            value if value == open => depth += 1,
            value if value == close => {
                depth -= 1;
                if depth == 0 {
                    return Some(&text[start..=index]);
                }
            }
            _ => {}
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::extract_json;
    use serde_json::json;

    #[test]
    fn parses_plain_json() {
        assert_eq!(extract_json(r#"{"a":1}"#), Some(json!({"a": 1})));
    }

    #[test]
    fn parses_fenced_json() {
        let text = "Sure!\n```json\n{\"action\":\"raise\",\"amount\":120}\n```\nDone.";
        assert_eq!(
            extract_json(text),
            Some(json!({"action": "raise", "amount": 120}))
        );
    }

    #[test]
    fn parses_balanced_json_embedded_in_prose() {
        let value = extract_json("I would call. {\"action\": \"call\", \"note\": \"a } b\"} end");
        assert_eq!(value, Some(json!({"action": "call", "note": "a } b"})));
    }

    #[test]
    fn ignores_invalid_json() {
        assert_eq!(extract_json("not json"), None);
    }
}
