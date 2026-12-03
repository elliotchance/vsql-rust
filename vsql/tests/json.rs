// The JSON type, which is read as its JSON text.

use std::io::Read;

use vsql::{Connection, Type, Value};

fn json_table() -> Connection {
    let conn = Connection::open_in_memory().unwrap();
    conn.execute_batch(
        "CREATE TABLE t (id INTEGER, j JSON);
         INSERT INTO t VALUES (1, JSON('{\"a\": [1, 2]}'));
         INSERT INTO t VALUES (2, JSON('[true, \"x\"]'));
         INSERT INTO t VALUES (3, JSON('null'));
         INSERT INTO t VALUES (4, NULL);",
    )
    .unwrap();
    conn
}

const EXPECTED: [Option<&str>; 4] = [
    Some("{\"a\":[1,2]}"),
    Some("[true,\"x\"]"),
    Some("null"),
    None,
];

#[test]
fn json_column() {
    let conn = json_table();
    let mut stmt = conn.prepare("SELECT j FROM t ORDER BY id").unwrap();
    let column = &stmt.columns()[0];
    assert_eq!(column.ty(), Type::Json);
    assert_eq!(column.ty().to_string(), "JSON");
    assert_eq!(column.length(), None);
    assert!(column.is_nullable());

    // A JSON is its (compact) JSON text, the JSON null is "null", and an SQL
    // NULL is None.
    let got: Vec<Option<String>> = stmt
        .query_map((), |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(got, EXPECTED.map(|s| s.map(String::from)));

    let values: Vec<Value> = stmt
        .query_map((), |r| r.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap();
    assert_eq!(values[0], Value::Text("{\"a\":[1,2]}".to_string()));
    assert_eq!(values[3], Value::Null);
}

#[test]
fn json_from_a_parameter() {
    let conn = json_table();
    conn.execute("INSERT INTO t VALUES (5, JSON(?))", ["{\"b\": {}}"])
        .unwrap();
    let got: String = conn
        .query_row("SELECT j FROM t WHERE id = 5", (), |r| r.get(0))
        .unwrap();
    assert_eq!(got, "{\"b\":{}}");
}

#[test]
fn json_streaming() {
    let conn = json_table();
    let mut stmt = conn.prepare("SELECT j FROM t ORDER BY id").unwrap();
    let mut rows = stmt.query_streaming(()).unwrap();
    for expected in EXPECTED {
        let mut row = rows.next().unwrap().unwrap();
        let got = row.reader(0).unwrap().map(|mut r| {
            let mut s = String::new();
            r.read_to_string(&mut s).unwrap();
            s
        });
        assert_eq!(got.as_deref(), expected);
    }
    assert!(rows.next().unwrap().is_none());
}

#[cfg(feature = "serde_json")]
#[test]
fn json_as_serde_json() {
    let conn = json_table();
    let got: serde_json::Value = conn
        .query_row("SELECT j FROM t WHERE id = 1", (), |r| r.get(0))
        .unwrap();
    assert_eq!(got, serde_json::json!({"a": [1, 2]}));
}
