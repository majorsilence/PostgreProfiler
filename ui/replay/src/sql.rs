//! What the replay needs to know about a statement's text: its bind parameters (as
//! `BuildParamLogString` wrote them), where the `$n` placeholders are, and whether it only reads.

/// One captured parameter value: `None` for SQL NULL, otherwise the quoted literal as captured
/// (`'it''s'`), which can be put into the statement as it is.
pub type Param = Option<String>;

/// Parse `$1 = '42', $2 = NULL, $3 = 'it''s'` into values by position (index 0 is `$1`).
pub fn parse_params(text: &str) -> Result<Vec<Param>, String> {
    let b = text.as_bytes();
    let mut i = 0;
    let mut out: Vec<Param> = Vec::new();
    let skip_ws = |i: &mut usize| {
        while *i < b.len() && b[*i].is_ascii_whitespace() {
            *i += 1;
        }
    };
    loop {
        skip_ws(&mut i);
        if i >= b.len() {
            break;
        }
        if b[i] != b'$' {
            return Err(format!("expected $ at byte {i}"));
        }
        i += 1;
        let start = i;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
        }
        let n: usize = text[start..i].parse().map_err(|_| format!("expected a parameter number at byte {start}"))?;
        if n == 0 {
            return Err("parameter numbers start at 1".to_string());
        }
        skip_ws(&mut i);
        if i >= b.len() || b[i] != b'=' {
            return Err(format!("expected = after ${n}"));
        }
        i += 1;
        skip_ws(&mut i);
        let value = if text[i..].starts_with("NULL") {
            i += 4;
            None
        } else if i < b.len() && b[i] == b'\'' {
            let start = i;
            i += 1;
            loop {
                if i >= b.len() {
                    return Err(format!("the value of ${n} is not closed (clipped?)"));
                }
                if b[i] == b'\'' {
                    if i + 1 < b.len() && b[i + 1] == b'\'' {
                        i += 2;
                        continue;
                    }
                    i += 1;
                    break;
                }
                i += 1;
            }
            Some(text[start..i].to_string())
        } else {
            return Err(format!("expected a quoted value or NULL for ${n}"));
        };
        if out.len() < n {
            out.resize(n, None);
        }
        out[n - 1] = value;
        skip_ws(&mut i);
        if i < b.len() {
            if b[i] != b',' {
                return Err(format!("expected , after ${n}"));
            }
            i += 1;
        }
    }
    Ok(out)
}

fn is_ident_byte(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

/// A dollar-quote tag starting at `i` (`$tag$` or `$$`), or None.
fn dollar_tag(b: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    if j < b.len() && b[j].is_ascii_digit() {
        return None;
    }
    while j < b.len() && (b[j].is_ascii_alphanumeric() || b[j] == b'_' || b[j] >= 0x80) {
        j += 1;
    }
    if j < b.len() && b[j] == b'$' {
        Some(j + 1 - i)
    } else {
        None
    }
}

/// Walk the statement and call `f` for every `$n` placeholder outside strings, quoted names and
/// comments, with its byte range and number. Returns the byte ranges of the rest unchanged.
fn placeholders(sql: &str, mut f: impl FnMut(usize, usize, usize)) {
    let b = sql.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            b'\'' => {
                // E'...' strings also escape with a backslash
                let escapes = i > 0 && (b[i - 1] == b'E' || b[i - 1] == b'e') && (i < 2 || !is_ident_byte(b[i - 2]));
                i += 1;
                while i < b.len() {
                    if escapes && b[i] == b'\\' {
                        i += 2;
                        continue;
                    }
                    if b[i] == b'\'' {
                        if i + 1 < b.len() && b[i + 1] == b'\'' {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'"' => {
                i += 1;
                while i < b.len() {
                    if b[i] == b'"' {
                        if i + 1 < b.len() && b[i + 1] == b'"' {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i += 1;
            }
            b'-' if i + 1 < b.len() && b[i + 1] == b'-' => {
                while i < b.len() && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if i + 1 < b.len() && b[i + 1] == b'*' => {
                let mut depth = 0;
                while i < b.len() {
                    if b[i] == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
                        depth += 1;
                        i += 2;
                    } else if b[i] == b'*' && i + 1 < b.len() && b[i + 1] == b'/' {
                        depth -= 1;
                        i += 2;
                        if depth == 0 {
                            break;
                        }
                    } else {
                        i += 1;
                    }
                }
            }
            b'$' if i > 0 && is_ident_byte(b[i - 1]) => i += 1, // part of a name
            b'$' => {
                if i + 1 < b.len() && b[i + 1].is_ascii_digit() {
                    let start = i;
                    i += 1;
                    while i < b.len() && b[i].is_ascii_digit() {
                        i += 1;
                    }
                    if let Ok(n) = sql[start + 1..i].parse::<usize>() {
                        f(start, i, n);
                    }
                } else if let Some(len) = dollar_tag(b, i) {
                    let tag = &sql[i..i + len];
                    match sql[i + len..].find(tag) {
                        Some(p) => i = i + len + p + len,
                        None => i = b.len(),
                    }
                } else {
                    i += 1;
                }
            }
            _ => i += 1,
        }
    }
}

/// The highest placeholder number in the statement (0 if it has none).
pub fn max_placeholder(sql: &str) -> usize {
    let mut max = 0;
    placeholders(sql, |_, _, n| max = max.max(n));
    max
}

/// Put the captured values in place of the placeholders. Fails if a placeholder has no value.
pub fn inline_params(sql: &str, params: &[Param]) -> Result<String, String> {
    let mut out = String::with_capacity(sql.len() + 16 * params.len());
    let mut last = 0;
    let mut missing = None;
    placeholders(sql, |start, end, n| {
        out.push_str(&sql[last..start]);
        match params.get(n - 1) {
            Some(Some(v)) => out.push_str(v),
            Some(None) => out.push_str("NULL"),
            None => {
                missing.get_or_insert(n);
                out.push_str(&sql[start..end]);
            }
        }
        last = end;
    });
    if let Some(n) = missing {
        return Err(format!("no value for ${n}"));
    }
    out.push_str(&sql[last..]);
    Ok(out)
}

/// The first word of the statement, upper-cased, after comments and white space.
pub fn first_word(sql: &str) -> String {
    let mut s = sql.trim_start();
    loop {
        if let Some(rest) = s.strip_prefix("--") {
            s = rest.split_once('\n').map_or("", |(_, r)| r).trim_start();
        } else if let Some(rest) = s.strip_prefix("/*") {
            s = rest.split_once("*/").map_or("", |(_, r)| r).trim_start();
        } else if let Some(rest) = s.strip_prefix('(') {
            s = rest.trim_start();
        } else {
            break;
        }
    }
    s.chars().take_while(|c| c.is_ascii_alphabetic()).collect::<String>().to_ascii_uppercase()
}

/// Statements a read-only replay runs: queries and the statements around them (transaction
/// control, settings). Writes inside them still fail, because the sessions are read-only.
pub fn is_reading(sql: &str) -> bool {
    matches!(
        first_word(sql).as_str(),
        "SELECT" | "WITH" | "VALUES" | "TABLE" | "SHOW" | "SET" | "RESET" | "BEGIN" | "START" | "COMMIT" | "END"
            | "ROLLBACK" | "ABORT" | "SAVEPOINT" | "RELEASE" | "EXPLAIN" | "FETCH" | "DECLARE" | "CLOSE" | "MOVE"
    )
}

/// COPY to or from the client needs the copy protocol, which a replay cannot feed.
pub fn is_client_copy(sql: &str) -> bool {
    if first_word(sql) != "COPY" {
        return false;
    }
    let u = sql.to_ascii_uppercase();
    u.contains("STDIN") || u.contains("STDOUT")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_parameters() {
        let p = parse_params("$1 = '42', $2 = NULL, $3 = 'it''s, here'").unwrap();
        assert_eq!(p, vec![Some("'42'".into()), None, Some("'it''s, here'".into())]);
        assert_eq!(parse_params("").unwrap(), Vec::<Param>::new());
        assert_eq!(parse_params("$2 = 'b'").unwrap(), vec![None, Some("'b'".into())]);
        assert!(parse_params("$1 = 'abc").is_err());
        assert!(parse_params("$1 = 42").is_err());
        assert!(parse_params("x").is_err());
    }

    #[test]
    fn multi_line_values() {
        let p = parse_params("$1 = 'a\nb', $2 = ''").unwrap();
        assert_eq!(p, vec![Some("'a\nb'".into()), Some("''".into())]);
    }

    #[test]
    fn inlines_placeholders_only() {
        let p = vec![Some("'7'".to_string()), None];
        let sql = "SELECT $1, '$1', \"$1\", $2 -- $1\n /* $1 /* $2 */ */ FROM t WHERE a$1 = $1::int AND b = $$ $1 $$";
        assert_eq!(
            inline_params(sql, &p).unwrap(),
            "SELECT '7', '$1', \"$1\", NULL -- $1\n /* $1 /* $2 */ */ FROM t WHERE a$1 = '7'::int AND b = $$ $1 $$"
        );
    }

    #[test]
    fn dollar_quotes_with_tags_and_e_strings() {
        let p = vec![Some("'x'".to_string())];
        assert_eq!(inline_params("SELECT $f$ $1 $f$, $1", &p).unwrap(), "SELECT $f$ $1 $f$, 'x'");
        assert_eq!(inline_params(r"SELECT E'\' $1', $1", &p).unwrap(), r"SELECT E'\' $1', 'x'");
        assert_eq!(inline_params("SELECT $10", &p).unwrap_err(), "no value for $10");
        assert_eq!(max_placeholder("SELECT $1 + $12, '$99'"), 12);
        assert_eq!(max_placeholder("SELECT 1"), 0);
    }

    #[test]
    fn classifies_statements() {
        assert!(is_reading("  /* hi */ -- x\n select 1"));
        assert!(is_reading("(SELECT 1) UNION (SELECT 2)"));
        assert!(is_reading("begin"));
        assert!(!is_reading("UPDATE t SET a = 1"));
        assert!(!is_reading("CREATE TABLE x (a int)"));
        assert!(is_client_copy("COPY t FROM STDIN"));
        assert!(!is_client_copy("COPY t FROM '/tmp/x'"));
        assert_eq!(first_word("  insert into t values (1)"), "INSERT");
    }
}
