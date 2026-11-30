//! Reading a browser's "Copy as cURL" into a [`WebSession`]: how the owner
//! logs the bot in to a provider's web app without the bot ever seeing a
//! password. Pure, so it is unit-tested.
//!
//! Handles the bash form browsers emit: `'…'`, `"…"` and `$'…'` quoting,
//! backslash line continuations, `-H`/`--header` and `-b`/`--cookie`. Phone
//! keyboards' "smart" punctuation (curly quotes, `—` for `--`) is undone first.

use url::Url;

use super::session::WebSession;

/// The request a pasted cURL command makes.
#[derive(Debug)]
pub struct CurlRequest {
    pub url: Url,
    pub session: WebSession,
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum CurlError {
    #[error("that isn't a curl command")]
    NotCurl,
    #[error("the curl command has an unterminated quote")]
    Unterminated,
    #[error("the curl command has no URL")]
    NoUrl,
    #[error("the curl command has no headers; use the browser's \"Copy as cURL\"")]
    NoHeaders,
}

/// Flags whose value is skipped (the body and method don't matter here).
const VALUE_FLAGS: &[&str] = &[
    "-X",
    "--request",
    "-d",
    "--data",
    "--data-raw",
    "--data-binary",
    "--data-urlencode",
    "-e",
    "--referer",
];

pub fn parse(command: &str) -> Result<CurlRequest, CurlError> {
    let tokens = tokenize(&normalise(command))?;
    let mut tokens = tokens.into_iter();
    if tokens.next().as_deref() != Some("curl") {
        return Err(CurlError::NotCurl);
    }

    let mut url = None;
    let mut session = WebSession::default();
    while let Some(token) = tokens.next() {
        match token.as_str() {
            "-H" | "--header" => {
                if let Some((name, value)) =
                    tokens.next().as_deref().and_then(|h| h.split_once(':'))
                {
                    session.set_header(name, value);
                }
            }
            "-b" | "--cookie" => {
                if let Some(cookie) = tokens.next() {
                    session.set_header("cookie", cookie);
                }
            }
            "-A" | "--user-agent" => {
                if let Some(agent) = tokens.next() {
                    session.set_header("user-agent", agent);
                }
            }
            flag if VALUE_FLAGS.contains(&flag) => {
                tokens.next();
            }
            flag if flag.starts_with('-') => {}
            candidate if url.is_none() => url = Url::parse(candidate).ok(),
            _ => {}
        }
    }

    let url = url.ok_or(CurlError::NoUrl)?;
    if session.is_empty() {
        return Err(CurlError::NoHeaders);
    }
    Ok(CurlRequest { url, session })
}

/// Undoes smart punctuation a phone keyboard may have applied.
fn normalise(command: &str) -> String {
    command
        .replace(['\u{2014}', '\u{2013}'], "--")
        .replace(['\u{2018}', '\u{2019}'], "'")
        .replace(['\u{201C}', '\u{201D}'], "\"")
}

/// Splits a bash command line into words.
fn tokenize(command: &str) -> Result<Vec<String>, CurlError> {
    let mut tokens = Vec::new();
    let mut chars = command.chars().peekable();
    let mut current = String::new();
    let mut in_word = false;

    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    tokens.push(std::mem::take(&mut current));
                    in_word = false;
                }
            }
            '\\' => match chars.next() {
                // A line continuation.
                Some('\n') => {}
                Some('\r') => {
                    if chars.peek() == Some(&'\n') {
                        chars.next();
                    }
                }
                Some(other) => {
                    current.push(other);
                    in_word = true;
                }
                None => {}
            },
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(other) => current.push(other),
                        None => return Err(CurlError::Unterminated),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(next @ ('"' | '\\' | '$' | '`')) => current.push(next),
                            Some('\n') => {}
                            Some(other) => {
                                current.push('\\');
                                current.push(other);
                            }
                            None => return Err(CurlError::Unterminated),
                        },
                        Some(other) => current.push(other),
                        None => return Err(CurlError::Unterminated),
                    }
                }
            }
            '$' if chars.peek() == Some(&'\'') => {
                chars.next();
                in_word = true;
                ansi_c_quoted(&mut chars, &mut current)?;
            }
            other => {
                current.push(other);
                in_word = true;
            }
        }
    }
    if in_word {
        tokens.push(current);
    }
    Ok(tokens)
}

/// The body of a `$'…'` string, with its backslash escapes.
fn ansi_c_quoted(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    out: &mut String,
) -> Result<(), CurlError> {
    loop {
        match chars.next() {
            Some('\'') => return Ok(()),
            Some('\\') => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some(code @ ('x' | 'u')) => {
                    let width = if code == 'x' { 2 } else { 4 };
                    let hex: String = (0..width)
                        .map_while(|_| chars.next_if(char::is_ascii_hexdigit))
                        .collect();
                    if let Some(decoded) =
                        u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32)
                    {
                        out.push(decoded);
                    }
                }
                Some(other) => out.push(other),
                None => return Err(CurlError::Unterminated),
            },
            Some(other) => out.push(other),
            None => return Err(CurlError::Unterminated),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COPIED: &str = r#"curl 'https://shop.example/v1/layout/track?cart_id=2&order_id=1' \
  -X 'POST' \
  -H 'accept: */*' \
  -H 'accept-encoding: gzip, deflate, br' \
  -H 'access_token: v2::token' \
  -b $'session=abc; note=it\'s' \
  -H "x-quoted: say \"hi\"" \
  --data-raw '{}' \
  --compressed"#;

    #[test]
    fn a_copied_command_becomes_a_session() {
        let request = parse(COPIED).unwrap();
        assert_eq!(request.url.path(), "/v1/layout/track");
        let session = request.session;
        assert_eq!(session.header("access_token"), Some("v2::token"));
        assert_eq!(session.header("accept"), Some("*/*"));
        assert_eq!(session.header("x-quoted"), Some("say \"hi\""));
        assert_eq!(session.cookie("note").as_deref(), Some("it's"));
        assert!(session.header("accept-encoding").is_none());
    }

    #[test]
    fn smart_punctuation_is_undone() {
        let request = parse(
            "curl \u{2018}https://shop.example/x\u{2019} \u{2014}header \u{2018}a: 1\u{2019}",
        )
        .unwrap();
        assert_eq!(request.session.header("a"), Some("1"));
    }

    #[test]
    fn bad_input_is_explained() {
        assert_eq!(parse("wget x").unwrap_err(), CurlError::NotCurl);
        assert_eq!(
            parse("curl 'https://x").unwrap_err(),
            CurlError::Unterminated
        );
        assert_eq!(parse("curl -H 'a: 1'").unwrap_err(), CurlError::NoUrl);
        assert_eq!(
            parse("curl https://x.test/").unwrap_err(),
            CurlError::NoHeaders
        );
    }
}
