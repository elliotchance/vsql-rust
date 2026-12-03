// Rewrites the SQL that SeaORM builds for MySQL into SQL that vsql accepts.

use vsql::Value;

/// Rewrites `sql` (with its `?` parameters):
///
/// - A `` `quoted` `` identifier is `"quoted"`.
/// - The parameter of `LIMIT ?` or `OFFSET ?` is put in the SQL (vsql only
///   allows a literal there), and removed from the parameters.
/// - `VALUES ()` (a row of defaults) is `DEFAULT VALUES`.
///
/// String literals, `"quoted"` identifiers and comments are left as they are.
pub(crate) fn rewrite(sql: &str, params: Vec<Value>) -> (String, Vec<Value>) {
    let bytes = sql.as_bytes();
    let mut out = String::with_capacity(sql.len());
    let mut inlined = vec![false; params.len()];
    let mut param = 0;
    // The last word, if nothing but whitespace has come after it.
    let mut word = "";
    let mut i = 0;

    while i < bytes.len() {
        let start = i;
        match bytes[i] {
            quote @ (b'\'' | b'"') => {
                // A doubled quote ends the literal and starts another.
                i = (find(bytes, i + 1, |b| b == quote) + 1).min(bytes.len());
                out.push_str(&sql[start..i]);
            }
            b'`' => {
                out.push('"');
                i += 1;
                while i < bytes.len() {
                    match bytes[i] {
                        b'`' if bytes.get(i + 1) == Some(&b'`') => {
                            out.push('`');
                            i += 1;
                        }
                        b'`' => break,
                        b'"' => out.push_str("\"\""),
                        _ => {
                            let end = find(bytes, i, |b| b == b'`' || b == b'"');
                            out.push_str(&sql[i..end]);
                            i = end - 1;
                        }
                    }
                    i += 1;
                }
                out.push('"');
                i += 1;
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i = find(bytes, i, |b| b == b'\n');
                out.push_str(&sql[start..i]);
            }
            b'/' if bytes.get(i + 1) == Some(&b'*') => {
                i = sql[i + 2..]
                    .find("*/")
                    .map_or(bytes.len(), |end| i + 2 + end + 2);
                out.push_str(&sql[start..i]);
            }
            b'?' => {
                let limit =
                    word.eq_ignore_ascii_case("LIMIT") || word.eq_ignore_ascii_case("OFFSET");
                match params.get(param) {
                    Some(Value::Integer(n)) if limit => {
                        out.push_str(&n.to_string());
                        inlined[param] = true;
                    }
                    _ => out.push('?'),
                }
                param += 1;
                i += 1;
            }
            b if is_word(b) => {
                i = find(bytes, i, |b| !is_word(b));
                let w = &sql[start..i];
                match empty_row(&sql[i..]) {
                    Some(len) if w.eq_ignore_ascii_case("VALUES") => {
                        out.push_str("DEFAULT VALUES");
                        i += len;
                    }
                    _ => out.push_str(w),
                }
                word = w;
                continue;
            }
            b if b.is_ascii_whitespace() => {
                out.push(b as char);
                i += 1;
                continue;
            }
            _ => {
                i = find(bytes, i + 1, |b| {
                    !b.is_ascii_punctuation() || b"'\"`-/?_".contains(&b)
                });
                out.push_str(&sql[start..i]);
            }
        }
        word = "";
    }

    let params = params
        .into_iter()
        .zip(inlined)
        .filter(|(_, inlined)| !inlined)
        .map(|(param, _)| param)
        .collect();

    (out, params)
}

/// The index of the first byte from `from` that matches, or the length.
fn find(bytes: &[u8], from: usize, f: impl Fn(u8) -> bool) -> usize {
    bytes[from.min(bytes.len())..]
        .iter()
        .position(|&b| f(b))
        .map_or(bytes.len(), |n| from + n)
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80
}

/// The length of `()` at the start of `sql` (with any whitespace before and in
/// it), if it's the only row (no `,` follows it).
fn empty_row(sql: &str) -> Option<usize> {
    let rest = sql
        .trim_start()
        .strip_prefix('(')?
        .trim_start()
        .strip_prefix(')')?;
    if rest.trim_start().starts_with(',') {
        return None;
    }

    Some(sql.len() - rest.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sql(sql: &str) -> String {
        rewrite(sql, Vec::new()).0
    }

    #[test]
    fn identifiers() {
        assert_eq!(
            sql("SELECT `a`.`b c`, `x``y`, `q\"r` FROM `a`"),
            r#"SELECT "a"."b c", "x`y", "q""r" FROM "a""#
        );
        assert_eq!(sql(r#"SELECT "`a`", '`b`'"#), r#"SELECT "`a`", '`b`'"#);
        assert_eq!(sql("SELECT `ünï`"), r#"SELECT "ünï""#);
        // Not closed.
        assert_eq!(sql("SELECT `a"), r#"SELECT "a""#);
    }

    #[test]
    fn strings() {
        assert_eq!(sql("SELECT 'it''s `a`', '?'"), "SELECT 'it''s `a`', '?'");
        assert_eq!(sql("SELECT 'a"), "SELECT 'a");
        assert_eq!(sql(r#"SELECT "a"#), r#"SELECT "a"#);
    }

    #[test]
    fn comments() {
        assert_eq!(
            sql("SELECT 1 -- don't `a`\n, `b` /* it's `c` */ - 2 / 3"),
            "SELECT 1 -- don't `a`\n, \"b\" /* it's `c` */ - 2 / 3"
        );
        assert_eq!(sql("SELECT 1 -- `a`"), "SELECT 1 -- `a`");
        assert_eq!(sql("SELECT 1 /* `a`"), "SELECT 1 /* `a`");
    }

    #[test]
    fn limit_offset() {
        let params = vec![
            Value::Text("a".into()),
            Value::Integer(10),
            Value::Integer(20),
            Value::Integer(30),
        ];
        assert_eq!(
            rewrite(
                "SELECT `a` FROM `t` WHERE `a` = ? AND `b` IN (SELECT `b` FROM `u` limit ?) LIMIT ? OFFSET\n?",
                params
            ),
            (
                r#"SELECT "a" FROM "t" WHERE "a" = ? AND "b" IN (SELECT "b" FROM "u" limit 10) LIMIT 20 OFFSET
30"#
                .to_string(),
                vec![Value::Text("a".into())]
            )
        );

        // Only an integer is put in the SQL, and only after LIMIT or OFFSET.
        let params = vec![Value::Integer(1), Value::Text("a".into())];
        assert_eq!(
            rewrite("SELECT ? LIMIT ?", params.clone()),
            ("SELECT ? LIMIT ?".to_string(), params)
        );
        let params = vec![Value::Integer(1)];
        assert_eq!(
            rewrite("SELECT 1 FROM t AS limit, ? LIMIT ?", params.clone()),
            ("SELECT 1 FROM t AS limit, ? LIMIT ?".to_string(), params)
        );
    }

    #[test]
    fn default_values() {
        assert_eq!(
            sql("INSERT INTO `t` VALUES ( )"),
            r#"INSERT INTO "t" DEFAULT VALUES"#
        );
        assert_eq!(
            sql("INSERT INTO `t` values()"),
            r#"INSERT INTO "t" DEFAULT VALUES"#
        );
        assert_eq!(
            sql("INSERT INTO `t` VALUES (), ()"),
            r#"INSERT INTO "t" VALUES (), ()"#
        );
        assert_eq!(
            sql("INSERT INTO `t` (`a`) VALUES (?)"),
            r#"INSERT INTO "t" ("a") VALUES (?)"#
        );
        assert_eq!(sql("SELECT x()"), "SELECT x()");
    }

    #[test]
    fn punctuation() {
        assert_eq!(sql("SELECT (1+2)*3, a.b<=c"), "SELECT (1+2)*3, a.b<=c");
        assert_eq!(sql("SELECT (`a`)"), r#"SELECT ("a")"#);
    }
}
