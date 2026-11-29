//! A custom function and a virtual table, registered with the raw API. They're
//! the examples that vsql and its clients use.

use std::ffi::c_void;
use std::ptr;
use vsql_sys::*;

/// no_pennies(amount DOUBLE PRECISION) RETURNS DOUBLE PRECISION rounds to 0.05.
/// It's NULL for NULL, and fails for a negative amount.
unsafe extern "C" fn no_pennies(call: VSQLHFUNC, _: SQLSMALLINT, _: SQLPOINTER) -> SQLRETURN {
    let (mut ty, mut size, mut digits) = (0, 0, 0);
    if VSQLDescribeArgument(call, 1, &mut ty, &mut size, &mut digits) != SQL_SUCCESS
        || ty != SQL_DOUBLE
    {
        return SQL_ERROR;
    }
    let (mut amount, mut ind): (f64, SQLINTEGER) = (0.0, 0);
    let ptr = &mut amount as *mut f64 as SQLPOINTER;
    if VSQLGetArgument(call, 1, SQL_DOUBLE, ptr, 0, &mut ind) != SQL_SUCCESS {
        return SQL_ERROR;
    }
    if ind == SQL_NULL_DATA {
        return SQL_SUCCESS;
    }
    if amount < 0.0 {
        let message = b"amount is negative";
        VSQLSetError(
            call,
            b"22003\0".as_ptr(),
            message.as_ptr(),
            message.len() as i16,
        );
        return SQL_ERROR;
    }
    let mut result = (amount / 0.05).round() * 0.05;
    VSQLSetResult(call, SQL_DOUBLE, &mut result as *mut f64 as SQLPOINTER, 0)
}

/// Sets a column to a string, which is cast to the column's type.
unsafe fn set_string(table: VSQLHTABLE, column: SQLSMALLINT, value: &str) {
    let ptr = value.as_ptr() as *mut c_void;
    let len = value.len() as SQLINTEGER;
    assert_eq!(
        VSQLSetColumn(table, column, SQL_CHAR, ptr, len),
        SQL_SUCCESS
    );
}

/// The rows of produce in the first batch, then the end.
unsafe extern "C" fn produce(table: VSQLHTABLE, batch: SQLINTEGER, _: SQLPOINTER) -> SQLRETURN {
    if batch > 0 {
        return VSQLEndTable(table);
    }
    let rows = [
        ("Apple", "0.42", "TRUE", Some("2026-11-20")),
        ("Banana", "0.28", "FALSE", Some("2026-11-25")),
        ("Avocado", "1.67", "TRUE", None),
    ];
    for (name, price, organic, picked) in rows {
        set_string(table, 1, name);
        set_string(table, 2, price);
        set_string(table, 3, organic);
        if let Some(picked) = picked {
            set_string(table, 4, picked);
        }
        assert_eq!(VSQLAddRow(table), SQL_SUCCESS);
    }
    SQL_SUCCESS
}

unsafe fn exec(stmt: SQLHSTMT, sql: &str) -> SQLRETURN {
    SQLExecDirect(stmt, sql.as_ptr(), sql.len() as i32)
}

/// Column n of the fetched row as a string, or None for NULL.
unsafe fn get_string(stmt: SQLHSTMT, n: SQLSMALLINT) -> Option<String> {
    let (mut buf, mut ind) = ([0u8; 100], 0);
    let ptr = buf.as_mut_ptr() as SQLPOINTER;
    assert_eq!(
        SQLGetData(stmt, n, SQL_CHAR, ptr, 100, &mut ind),
        SQL_SUCCESS
    );
    (ind != SQL_NULL_DATA).then(|| String::from_utf8_lossy(&buf[..ind as usize]).into_owned())
}

unsafe fn get_double(stmt: SQLHSTMT, n: SQLSMALLINT) -> f64 {
    let (mut x, mut ind) = (0.0f64, 0);
    let ptr = &mut x as *mut f64 as SQLPOINTER;
    assert_eq!(
        SQLGetData(stmt, n, SQL_DOUBLE, ptr, 8, &mut ind),
        SQL_SUCCESS
    );
    x
}

#[test]
fn custom_function_and_virtual_table() {
    unsafe {
        let (mut env, mut dbc, mut stmt) = (0, 0, 0);
        assert_eq!(SQLAllocHandle(SQL_HANDLE_ENV, 0, &mut env), SQL_SUCCESS);
        assert_eq!(SQLAllocHandle(SQL_HANDLE_DBC, env, &mut dbc), SQL_SUCCESS);
        let name = b":memory:";
        let (null, len) = (ptr::null(), name.len() as i16);
        assert_eq!(
            SQLConnect(dbc, name.as_ptr(), len, null, 0, null, 0),
            SQL_SUCCESS
        );

        let create = b"CREATE FUNCTION no_pennies(amount DOUBLE PRECISION) \
                       RETURNS DOUBLE PRECISION LANGUAGE C NO SQL EXTERNAL";
        let len = create.len() as i16;
        assert_eq!(
            VSQLCreateFunction(dbc, create.as_ptr(), len, Some(no_pennies), ptr::null_mut()),
            SQL_SUCCESS
        );
        let create = b"CREATE VIRTUAL TABLE produce (name VARCHAR(50), price NUMERIC(5, 2), \
                       organic BOOLEAN, picked DATE)";
        let len = create.len() as i16;
        assert_eq!(
            VSQLCreateVirtualTable(dbc, create.as_ptr(), len, Some(produce), ptr::null_mut()),
            SQL_SUCCESS
        );
        assert_eq!(SQLAllocHandle(SQL_HANDLE_STMT, dbc, &mut stmt), SQL_SUCCESS);

        // The function.
        let sql = "CREATE TABLE products (product_name VARCHAR(50), price DOUBLE PRECISION)";
        assert_eq!(exec(stmt, sql), SQL_SUCCESS);
        let sql = "INSERT INTO products VALUES ('Coffee', 3.47), ('Tea', NULL)";
        assert_eq!(exec(stmt, sql), SQL_SUCCESS);
        let sql = "SELECT product_name, no_pennies(price) AS total FROM products \
                   ORDER BY product_name";
        assert_eq!(exec(stmt, sql), SQL_SUCCESS);
        let mut got = Vec::new();
        while SQLFetch(stmt) == SQL_SUCCESS {
            let total = get_string(stmt, 2).map(|_| get_double(stmt, 2));
            got.push((get_string(stmt, 1).unwrap(), total));
        }
        SQLCloseCursor(stmt);
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, "Coffee");
        assert!((got[0].1.unwrap() - 3.45).abs() < 1e-9, "{got:?}");
        assert_eq!(got[1], ("Tea".to_string(), None));

        // The error from VSQLSetError.
        assert_eq!(exec(stmt, "VALUES no_pennies(-1.0)"), SQL_ERROR);
        let (mut state, mut native) = ([0u8; 6], 0);
        let (mut message, mut message_len) = ([0u8; 100], 0);
        SQLGetDiagRec(
            SQL_HANDLE_STMT,
            stmt,
            1,
            state.as_mut_ptr(),
            &mut native,
            message.as_mut_ptr(),
            message.len() as i16,
            &mut message_len,
        );
        let message = String::from_utf8_lossy(&message[..message_len as usize]);
        assert_eq!(&state[..5], b"22003", "{message}");
        assert!(message.contains("amount is negative"), "{message}");

        // The virtual table.
        let sql = "SELECT name, price, picked FROM produce WHERE organic ORDER BY price";
        assert_eq!(exec(stmt, sql), SQL_SUCCESS);
        let mut got = Vec::new();
        while SQLFetch(stmt) == SQL_SUCCESS {
            let name = get_string(stmt, 1).unwrap();
            got.push((name, get_string(stmt, 2).unwrap(), get_string(stmt, 3)));
        }
        SQLCloseCursor(stmt);
        assert_eq!(
            got,
            [
                // A DATE as SQL_CHAR is its literal.
                (
                    "Apple".to_string(),
                    "0.42".to_string(),
                    Some("DATE '2026-11-20'".to_string())
                ),
                ("Avocado".to_string(), "1.67".to_string(), None),
            ]
        );

        SQLFreeHandle(SQL_HANDLE_STMT, stmt);
        SQLDisconnect(dbc);
        SQLFreeHandle(SQL_HANDLE_DBC, dbc);
        SQLFreeHandle(SQL_HANDLE_ENV, env);
    }
}
