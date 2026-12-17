//! Python's string rules, where the output must read as the Python version printed it.

/// Whether Python's `str.isspace()` holds: Rust's whitespace plus the four
/// information separators (U+001C to U+001F), which Python counts and Rust does not.
pub fn is_python_space(character: char) -> bool {
    character.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&character)
}

/// Python's `text.strip()`.
pub fn strip(text: &str) -> &str {
    text.trim_matches(is_python_space)
}

/// Python's `text.lstrip()`.
pub fn strip_start(text: &str) -> &str {
    text.trim_start_matches(is_python_space)
}

/// Python's `" ".join(text.split())`: every run of whitespace becomes one space, none at the ends.
pub fn collapse_whitespace(text: &str) -> String {
    let mut collapsed = String::with_capacity(text.len());
    for word in text.split(is_python_space).filter(|word| !word.is_empty()) {
        if !collapsed.is_empty() {
            collapsed.push(' ');
        }
        collapsed.push_str(word);
    }
    collapsed
}

/// Python's `text[:count]`: the first `count` characters, not bytes.
pub fn first_characters(text: &str, count: usize) -> &str {
    match text.char_indices().nth(count) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}

/// Python's `len(text)`.
pub fn character_count(text: &str) -> usize {
    text.chars().count()
}

/// Python's `repr()` of a string, as `sys.exit(f"... {value!r}")` prints it.
pub fn python_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut repr = String::with_capacity(text.len() + 2);
    repr.push(quote);
    for character in text.chars() {
        match character {
            '\\' => repr.push_str("\\\\"),
            '\n' => repr.push_str("\\n"),
            '\r' => repr.push_str("\\r"),
            '\t' => repr.push_str("\\t"),
            _ if character == quote => {
                repr.push('\\');
                repr.push(character);
            }
            _ if character.is_control() => {
                let code = character as u32;
                if code <= 0xff {
                    repr.push_str(&format!("\\x{code:02x}"));
                } else if code <= 0xffff {
                    repr.push_str(&format!("\\u{code:04x}"));
                } else {
                    repr.push_str(&format!("\\U{code:08x}"));
                }
            }
            _ => repr.push(character),
        }
    }
    repr.push(quote);
    repr
}

/// Python's `format(number, "g")`: six significant digits, no trailing zeros.
pub fn format_general(number: f64) -> String {
    if number.is_nan() {
        return "nan".into();
    }
    if number.is_infinite() {
        return if number > 0.0 { "inf".into() } else { "-inf".into() };
    }
    if number == 0.0 {
        return if number.is_sign_negative() { "-0".into() } else { "0".into() };
    }
    let scientific = format!("{number:.5e}");
    let (mantissa, exponent) = scientific.split_once('e').expect("Rust writes an exponent");
    let exponent: i32 = exponent.parse().expect("the exponent is a number");
    if (-4..6).contains(&exponent) {
        let decimals = (5 - exponent).max(0) as usize;
        trim_fraction(&format!("{number:.decimals$}")).to_string()
    } else {
        let sign = if exponent < 0 { '-' } else { '+' };
        format!("{}e{sign}{:02}", trim_fraction(mantissa), exponent.abs())
    }
}

fn trim_fraction(number: &str) -> &str {
    if number.contains('.') {
        number.trim_end_matches('0').trim_end_matches('.')
    } else {
        number
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn general_format_reads_like_python() {
        assert_eq!(format_general(60.0), "60");
        assert_eq!(format_general(0.5), "0.5");
        assert_eq!(format_general(2.0), "2");
        assert_eq!(format_general(1e-5), "1e-05");
        assert_eq!(format_general(1234567.0), "1.23457e+06");
        assert_eq!(format_general(0.0001), "0.0001");
    }

    #[test]
    fn repr_picks_the_quote_python_picks() {
        assert_eq!(python_repr("abc"), "'abc'");
        assert_eq!(python_repr("it's"), "\"it's\"");
        assert_eq!(python_repr("a\nb"), "'a\\nb'");
    }

    #[test]
    fn whitespace_collapses_like_split_and_join() {
        assert_eq!(collapse_whitespace("  a \n\t b\u{1f}c  "), "a b c");
    }
}
