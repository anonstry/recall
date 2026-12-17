//! JSON as the Python version read it: decoded with `errors="ignore"`, judged
//! by Python's truthiness, printed by Python's `str()`.

use serde_json::Value;

/// The text of bytes that should be UTF-8, the bytes that are not dropped (Python's `errors="ignore"`).
pub fn decode_lossy(bytes: &[u8]) -> std::borrow::Cow<'_, str> {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.into(),
        Err(_) => bytes.utf8_chunks().map(|chunk| chunk.valid()).collect::<String>().into(),
    }
}

/// `json.loads(bytes.decode(errors="ignore"))`; None when it does not parse.
pub fn parse_lossy(bytes: &[u8]) -> Option<Value> {
    serde_json::from_str(&decode_lossy(bytes)).ok()
}

/// `json.loads(path.read_text(errors="ignore"))`; None when the file cannot be read or does not parse.
pub fn read_json(path: &std::path::Path) -> Option<Value> {
    parse_lossy(&universal_newlines(&std::fs::read(path).ok()?))
}

/// What a file opened in text mode reads: "\r\n" and "\r" become "\n".
pub fn universal_newlines(bytes: &[u8]) -> Vec<u8> {
    if !bytes.contains(&b'\r') {
        return bytes.to_vec();
    }
    let mut translated = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' {
            translated.push(b'\n');
            if bytes.get(i + 1) == Some(&b'\n') {
                i += 1;
            }
        } else {
            translated.push(bytes[i]);
        }
        i += 1;
    }
    translated
}

/// The lines of a file read in text mode, each with its "\n" when it has one.
pub fn text_lines(bytes: &[u8]) -> Vec<String> {
    let text = decode_lossy(&universal_newlines(bytes)).into_owned();
    text.split_inclusive('\n').map(str::to_string).collect()
}

/// Python's truthiness of a JSON value: null, false, 0, "", [] and {} are false.
pub fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64() != Some(0.0),
        Some(Value::String(text)) => !text.is_empty(),
        Some(Value::Array(items)) => !items.is_empty(),
        Some(Value::Object(fields)) => !fields.is_empty(),
    }
}

/// `value or default` for a value Python would use as text: the string, else nothing.
pub fn text_or_empty(value: Option<&Value>) -> &str {
    value.and_then(Value::as_str).unwrap_or("")
}

/// Whether Python's `value == 1` holds (True and 1.0 equal 1 there).
pub fn equals_one(value: Option<&Value>) -> bool {
    match value {
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(number)) => number.as_f64() == Some(1.0),
        _ => false,
    }
}

/// Whether Python sees an `int` (bools included), not a float.
pub fn is_python_int(value: &Value) -> bool {
    value.is_boolean() || value.as_i64().is_some() || value.as_u64().is_some()
}

/// A JSON number (or bool) as a float, for sorting and arithmetic.
pub fn number_of(value: &Value) -> Option<f64> {
    match value {
        Value::Bool(flag) => Some(*flag as i64 as f64),
        Value::Number(number) => number.as_f64(),
        _ => None,
    }
}

/// Python's `int(value)` for what JSON may hold; None where it raises.
pub fn python_int(value: &Value) -> Option<i64> {
    match value {
        Value::Bool(flag) => Some(*flag as i64),
        Value::Number(number) => number.as_i64().or_else(|| number.as_f64().filter(|f| f.is_finite()).map(|f| f.trunc() as i64)),
        Value::String(text) => crate::cli::python_int_text(text),
        _ => None,
    }
}

/// Python's `str()` of a JSON value, as an f-string prints it.
pub fn python_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Null => "None".into(),
        Value::Number(number) => match (number.as_i64(), number.as_u64(), number.as_f64()) {
            (Some(integer), _, _) => integer.to_string(),
            (_, Some(integer), _) => integer.to_string(),
            (_, _, Some(float)) if float.fract() == 0.0 && float.abs() < 1e16 => format!("{float:.1}"),
            (_, _, Some(float)) => float.to_string(),
            _ => number.to_string(),
        },
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_mode_lines_split_on_every_newline() {
        assert_eq!(text_lines(b"a\r\nb\rc\nd"), vec!["a\n", "b\n", "c\n", "d"]);
    }

    #[test]
    fn invalid_bytes_are_dropped() {
        assert_eq!(decode_lossy(b"a\xffb"), "ab");
    }
}
