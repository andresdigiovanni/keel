//! Credentials in text meant for a screen.

/// What follows one of these labels, after `:` or `=`, is a credential.
const SECRET_LABELS: [&str; 6] = [
    "api_key", "api-key", "apikey", "secret", "password", "token",
];

/// A labelled value or a bearer token shorter than this is not taken for
/// a credential (`api_key: not set`); an `sk-` key is only one when it is
/// at least this long.
const MIN_SECRET: usize = 8;
const MIN_SK_KEY: usize = 16;

const REDACTED: &str = "<REDACTED>";

/// How many bytes of `rest` are one value: up to whitespace, a quote, a
/// comma or a closing bracket, without the full stop that ends a
/// sentence.
fn value_len(rest: &str) -> usize {
    let end = rest
        .find(|c: char| c.is_whitespace() || "\"',;)]}".contains(c))
        .unwrap_or(rest.len());
    rest[..end].trim_end_matches('.').len()
}

/// Where a credential starts at byte `i` of `text` (`lower` is `text` in
/// ASCII lowercase, with the same offsets): the value after a label and
/// its `:` or `=`, after `Bearer `, or an `sk-` key. Also the shortest
/// value that counts and whether the value is made of key characters
/// only.
fn credential_at(text: &str, lower: &str, i: usize) -> Option<(usize, usize, bool)> {
    let rest = &lower[i..];
    let skip = |from: usize, set: &str| {
        from + lower[from..]
            .chars()
            .take_while(|c| set.contains(*c))
            .map(char::len_utf8)
            .sum::<usize>()
    };
    if let Some(label) = SECRET_LABELS.iter().find(|l| rest.starts_with(**l)) {
        let after = skip(i + label.len(), "\"' ");
        return lower[after..]
            .starts_with([':', '='])
            .then(|| (skip(after + 1, "\"' "), MIN_SECRET, false));
    }
    if rest.starts_with("bearer ") {
        return Some((skip(i + "bearer ".len(), " "), MIN_SECRET, false));
    }
    let inside_a_word = text[..i]
        .chars()
        .next_back()
        .is_some_and(char::is_alphanumeric);
    (rest.starts_with("sk-") && !inside_a_word).then_some((i, MIN_SK_KEY, true))
}

/// `text` with the credentials it carries replaced by `<REDACTED>`: the
/// value of an `api_key`, `secret`, `password` or `token` (after `:` or
/// `=`), a `Bearer` token and an `sk-…` key. An error is shown on screen
/// and stays in a terminal's scrollback; a provider may echo the key it
/// refused.
pub fn redact(text: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < text.len() {
        if let Some((start, min, key_chars_only)) = credential_at(text, &lower, i) {
            let len = if key_chars_only {
                text[start..]
                    .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
                    .unwrap_or(text.len() - start)
            } else {
                value_len(&text[start..])
            };
            if len >= min {
                out.push_str(&text[i..start]);
                out.push_str(REDACTED);
                i = start + len;
                continue;
            }
        }
        let c = text[i..].chars().next().unwrap_or_default();
        out.push(c);
        i += c.len_utf8().max(1);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::redact;

    #[test]
    fn labelled_values_bearer_tokens_and_sk_keys_are_redacted() {
        assert_eq!(redact("token=abcdefgh123 next"), "token=<REDACTED> next");
        assert_eq!(
            redact("Authorization: Bearer abcdefgh123"),
            "Authorization: Bearer <REDACTED>"
        );
        assert_eq!(redact("key sk-0123456789abcdef0"), "key <REDACTED>");
    }

    #[test]
    fn short_values_and_words_containing_sk_are_kept() {
        assert_eq!(redact("api_key: not set"), "api_key: not set");
        assert_eq!(redact("task-0123456789abcdef0"), "task-0123456789abcdef0");
    }

    #[test]
    fn a_value_in_quotes_after_a_label_is_redacted() {
        assert_eq!(
            redact(r#"{"password": "hunter2secret"}"#),
            r#"{"password": "<REDACTED>"}"#
        );
    }

    #[test]
    fn an_eight_character_labelled_value_is_the_shortest_redacted() {
        assert_eq!(redact("token=abcdefg"), "token=abcdefg");
        assert_eq!(redact("token=abcdefgh"), "token=<REDACTED>");
    }

    #[test]
    fn a_sixteen_character_sk_key_is_the_shortest_redacted() {
        assert_eq!(redact("sk-0123456789ab"), "sk-0123456789ab");
        assert_eq!(redact("sk-0123456789abc"), "<REDACTED>");
    }

    #[test]
    fn a_full_stop_after_a_value_stays_outside_the_redaction() {
        assert_eq!(redact("token=abcdefgh123."), "token=<REDACTED>.");
    }

    #[test]
    fn non_ascii_text_before_a_label_still_redacts() {
        assert_eq!(redact("İİİİ token=abcdefgh123"), "İİİİ token=<REDACTED>");
    }
}
