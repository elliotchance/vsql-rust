#![cfg(all(feature = "chrono", feature = "rust_decimal"))]

use sea_orm::entity::prelude::*;
use sea_orm::sea_query::ExprTrait;
use sea_orm::{
    ActiveValue::{NotSet, Set},
    ConnectionTrait, DatabaseConnection, DbBackend, PaginatorTrait, QueryOrder, QuerySelect,
    Statement, TransactionTrait,
};

mod cake {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "cake")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i32,
        pub name: String,
        pub price: Option<f64>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

// A column of each type.
mod thing {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "Things")]
    pub struct Model {
        #[sea_orm(primary_key, auto_increment = false)]
        pub id: i64,
        pub flag: Option<bool>,
        pub small: Option<i16>,
        pub int: Option<i32>,
        pub real: Option<f32>,
        pub double: Option<f64>,
        pub price: Option<Decimal>,
        pub text: Option<String>,
        pub data: Option<Vec<u8>>,
        pub day: Option<Date>,
        pub time: Option<Time>,
        pub at: Option<DateTime>,
        pub at_tz: Option<DateTimeWithTimeZone>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

// The primary key is an identity column.
mod numbered {
    use sea_orm::entity::prelude::*;

    #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
    #[sea_orm(table_name = "numbered")]
    pub struct Model {
        #[sea_orm(primary_key)]
        pub id: i32,
        pub name: Option<String>,
    }

    #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
    pub enum Relation {}

    impl ActiveModelBehavior for ActiveModel {}
}

async fn db() -> DatabaseConnection {
    let db = vsql_sea_orm::connect(":memory:").await.unwrap();
    db.execute_unprepared(
        r#"CREATE TABLE "cake" ("id" INTEGER PRIMARY KEY, "name" VARCHAR(100) NOT NULL, "price" DOUBLE PRECISION)"#,
    )
    .await
    .unwrap();
    db
}

fn cake(id: i32, name: &str, price: Option<f64>) -> cake::ActiveModel {
    cake::ActiveModel {
        id: Set(id),
        name: Set(name.to_string()),
        price: Set(price),
    }
}

async fn names(db: &impl ConnectionTrait) -> Vec<String> {
    cake::Entity::find()
        .order_by_asc(cake::Column::Id)
        .all(db)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect()
}

#[tokio::test]
async fn insert_find_update_delete() {
    let db = db().await;

    let chocolate = cake(1, "Chocolate", Some(9.5)).insert(&db).await.unwrap();
    assert_eq!(
        chocolate,
        cake::Model {
            id: 1,
            name: "Chocolate".to_string(),
            price: Some(9.5),
        }
    );
    cake::Entity::insert_many([cake(2, "Lemon", None), cake(3, "Carrot", Some(4.0))])
        .exec(&db)
        .await
        .unwrap();

    // Find.
    let lemon = cake::Entity::find_by_id(2).one(&db).await.unwrap().unwrap();
    assert_eq!(lemon.name, "Lemon");
    assert_eq!(lemon.price, None);
    assert_eq!(cake::Entity::find_by_id(4).one(&db).await.unwrap(), None);
    assert_eq!(names(&db).await, ["Chocolate", "Lemon", "Carrot"]);

    // Filter, order, limit and offset.
    let found: Vec<_> = cake::Entity::find()
        .filter(cake::Column::Name.contains("o"))
        .filter(cake::Column::Price.is_not_null())
        .order_by_desc(cake::Column::Name)
        .all(&db)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    assert_eq!(found, [1, 3]);
    let found = cake::Entity::find()
        .order_by_asc(cake::Column::Id)
        .limit(1)
        .offset(1)
        .all(&db)
        .await
        .unwrap();
    assert_eq!(found[0].name, "Lemon");
    assert_eq!(found.len(), 1);
    assert_eq!(
        cake::Entity::find()
            .filter(cake::Column::Id.is_in([1, 2]))
            .count(&db)
            .await
            .unwrap(),
        2
    );
    let pages = cake::Entity::find()
        .order_by_asc(cake::Column::Id)
        .paginate(&db, 2);
    assert_eq!(pages.num_pages().await.unwrap(), 2);
    assert_eq!(pages.fetch_page(1).await.unwrap()[0].name, "Carrot");

    // Update.
    let mut lemon: cake::ActiveModel = lemon.into();
    lemon.price = Set(Some(3.25));
    let lemon = lemon.update(&db).await.unwrap();
    assert_eq!(lemon.price, Some(3.25));
    let result = cake::Entity::update_many()
        .col_expr(cake::Column::Price, Expr::col(cake::Column::Price).mul(2))
        .filter(cake::Column::Price.lt(5))
        .exec(&db)
        .await
        .unwrap();
    assert_eq!(result.rows_affected, 2);
    let prices: Vec<_> = cake::Entity::find()
        .order_by_asc(cake::Column::Id)
        .all(&db)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.price)
        .collect();
    assert_eq!(prices, [Some(9.5), Some(6.5), Some(8.0)]);

    // Delete.
    lemon.delete(&db).await.unwrap();
    let result = cake::Entity::delete_many()
        .filter(cake::Column::Name.eq("Carrot"))
        .exec(&db)
        .await
        .unwrap();
    assert_eq!(result.rows_affected, 1);
    assert_eq!(names(&db).await, ["Chocolate"]);
}

#[tokio::test]
async fn types() {
    let db = vsql_sea_orm::connect(":memory:").await.unwrap();
    db.execute_unprepared(
        r#"CREATE TABLE "Things" (
            "id" BIGINT PRIMARY KEY,
            "flag" BOOLEAN,
            "small" SMALLINT,
            "int" INTEGER,
            "real" REAL,
            "double" DOUBLE PRECISION,
            "price" NUMERIC(10, 2),
            "text" VARCHAR(100),
            "data" VARBINARY(100),
            "day" DATE,
            "time" TIME(6),
            "at" TIMESTAMP(6),
            "at_tz" TIMESTAMP(6) WITH TIME ZONE
        )"#,
    )
    .await
    .unwrap();

    let at = chrono::NaiveDate::from_ymd_opt(2024, 2, 29)
        .unwrap()
        .and_hms_micro_opt(13, 14, 15, 123456)
        .unwrap();
    let full = thing::Model {
        id: 1,
        flag: Some(true),
        small: Some(-3),
        int: Some(70000),
        real: Some(1.5),
        double: Some(-2.25),
        price: Some(Decimal::new(1234, 2)),
        text: Some("it's".to_string()),
        data: Some(vec![0, 1, 255]),
        day: Some(at.date()),
        time: Some(at.time()),
        at: Some(at),
        at_tz: Some(
            at.and_local_timezone(chrono::FixedOffset::east_opt(5 * 3600 + 1800).unwrap())
                .unwrap(),
        ),
    };
    let empty = thing::Model {
        id: 2,
        flag: None,
        small: None,
        int: None,
        real: None,
        double: None,
        price: None,
        text: None,
        data: None,
        day: None,
        time: None,
        at: None,
        at_tz: None,
    };
    for model in [&full, &empty] {
        let active: thing::ActiveModel = model.clone().into();
        let active = active.reset_all();
        assert_eq!(&active.insert(&db).await.unwrap(), model);
    }
    assert_eq!(
        thing::Entity::find()
            .order_by_asc(thing::Column::Id)
            .all(&db)
            .await
            .unwrap(),
        [full, empty]
    );
}

// The values that a model can't have.
#[tokio::test]
async fn other_columns() {
    let db = vsql_sea_orm::connect(":memory:").await.unwrap();
    let rows = db
        .query_all_raw(Statement::from_string(
            DbBackend::MySql,
            "SELECT TIME '10:11:12+01:00' AS a, INTERVAL '3' DAY AS b, \
             CAST(1.5 AS DECFLOAT) AS c, CAST(NULL AS TIME WITH TIME ZONE) AS d, \
             CAST(NULL AS DECFLOAT) AS e, 2 AS \"MixedCase\", \
             CAST(NULL AS BIGINT) AS f, JSON('{\"a\": [1, 2]}') AS g, \
             JSON('null') AS h, CAST(NULL AS JSON) AS i",
        ))
        .await
        .unwrap();
    let row = &rows[0];
    assert_eq!(
        row.try_get::<String>("", "a").unwrap(),
        "10:11:12.000000+01:00"
    );
    assert_eq!(
        row.try_get::<String>("", "b").unwrap(),
        "INTERVAL '3' DAY(2)"
    );
    assert_eq!(
        row.try_get::<Decimal>("", "c").unwrap(),
        Decimal::new(15, 1)
    );
    assert_eq!(row.try_get::<Option<String>>("", "d").unwrap(), None);
    assert_eq!(row.try_get::<Option<Decimal>>("", "e").unwrap(), None);
    assert_eq!(row.try_get::<i32>("", "MixedCase").unwrap(), 2);
    assert_eq!(row.try_get::<Option<i64>>("", "f").unwrap(), None);
    // A JSON is its JSON text.
    assert_eq!(row.try_get::<String>("", "g").unwrap(), "{\"a\":[1,2]}");
    assert_eq!(row.try_get::<String>("", "h").unwrap(), "null");
    assert_eq!(row.try_get::<Option<String>>("", "i").unwrap(), None);

    // Out of the range of a Decimal.
    let result = db
        .query_all_raw(Statement::from_string(
            DbBackend::MySql,
            "SELECT CAST('1E+100' AS DECFLOAT) AS x",
        ))
        .await;
    assert!(matches!(result, Err(DbErr::Type(_))), "{result:?}");
}

#[tokio::test]
async fn parameters() {
    use sea_orm::sea_query::{Enum, OptionEnum};

    let db = vsql_sea_orm::connect(":memory:").await.unwrap();
    let get = |value: Value| {
        let db = &db;
        async move {
            let rows = db
                .query_all_raw(Statement::from_sql_and_values(
                    DbBackend::MySql,
                    "SELECT CAST(? AS VARCHAR(100)) AS x",
                    [value],
                ))
                .await?;
            rows[0].try_get::<Option<String>>("", "x")
        }
    };
    let text = |value: Value| {
        let get = &get;
        async move { get(value).await.unwrap().unwrap() }
    };

    assert_eq!(text(Value::TinyInt(Some(-1))).await, "-1");
    assert_eq!(text(Value::TinyUnsigned(Some(1))).await, "1");
    assert_eq!(text(Value::SmallUnsigned(Some(2))).await, "2");
    assert_eq!(text(Value::Unsigned(Some(3))).await, "3");
    assert_eq!(
        text(Value::BigUnsigned(Some(u64::MAX))).await,
        "18446744073709551615"
    );
    assert_eq!(text(Value::Float(Some(0.5))).await, "5.0E-1");
    assert_eq!(text(Value::Char(Some('x'))).await, "x");
    assert_eq!(
        text(Value::Enum(OptionEnum::Some(Box::new(Enum {
            type_name: "color".into(),
            value: "red".into(),
        }))))
        .await,
        "red"
    );
    assert_eq!(
        get(Value::Enum(OptionEnum::None("color".into())))
            .await
            .unwrap(),
        None
    );
    assert_eq!(get(Value::Int(None)).await.unwrap(), None);

    let at = chrono::DateTime::from_timestamp(86400, 0).unwrap();
    assert_eq!(
        text(Value::ChronoDateTimeUtc(Some(at))).await,
        "TIMESTAMP '1970-01-02 00:00:00.000000+00:00'"
    );
    assert_eq!(
        text(Value::ChronoDateTimeLocal(Some(
            at.with_timezone(&chrono::Local)
        )))
        .await,
        text(Value::ChronoDateTimeWithTimeZone(Some(
            at.with_timezone(&chrono::Local).fixed_offset()
        )))
        .await
    );

    #[cfg(feature = "time")]
    {
        let at = time::macros::datetime!(2024-02-29 13:14:15.5 +01:00);
        assert_eq!(
            text(Value::TimeDate(Some(at.date()))).await,
            "DATE '2024-02-29'"
        );
        assert_eq!(
            text(Value::TimeTime(Some(at.time()))).await,
            "TIME '13:14:15.500000'"
        );
        assert_eq!(
            text(Value::TimeDateTime(Some(time::PrimitiveDateTime::new(
                at.date(),
                at.time()
            ))))
            .await,
            "TIMESTAMP '2024-02-29 13:14:15.500000'"
        );
        assert_eq!(
            text(Value::TimeDateTimeWithTimeZone(Some(at))).await,
            "TIMESTAMP '2024-02-29 13:14:15.500000+01:00'"
        );
    }

    let result = get(Value::Json(Some(Box::new(Json::Bool(true))))).await;
    assert!(matches!(result, Err(DbErr::Type(_))), "{result:?}");
}

#[tokio::test]
async fn transactions() {
    let db = db().await;

    // Committed.
    db.transaction::<_, _, DbErr>(|txn| {
        Box::pin(async move {
            cake(1, "Chocolate", None).insert(txn).await?;
            Ok(())
        })
    })
    .await
    .unwrap();

    // Rolled back by an error.
    let result = db
        .transaction::<_, (), DbErr>(|txn| {
            Box::pin(async move {
                cake(2, "Lemon", None).insert(txn).await?;
                Err(DbErr::Custom("no".to_string()))
            })
        })
        .await;
    assert!(result.is_err());
    assert_eq!(names(&db).await, ["Chocolate"]);

    // Rolled back, explicitly and when it's dropped.
    let txn = db.begin().await.unwrap();
    cake(3, "Carrot", None).insert(&txn).await.unwrap();
    assert_eq!(names(&txn).await, ["Chocolate", "Carrot"]);
    txn.rollback().await.unwrap();
    {
        let txn = db.begin().await.unwrap();
        cake(4, "Banana", None).insert(&txn).await.unwrap();
    }
    assert_eq!(names(&db).await, ["Chocolate"]);

    // Nested transactions are savepoints.
    let txn = db.begin().await.unwrap();
    cake(5, "Apple", None).insert(&txn).await.unwrap();
    {
        let inner = txn.begin().await.unwrap();
        cake(6, "Pear", None).insert(&inner).await.unwrap();
        let innermost = inner.begin().await.unwrap();
        cake(7, "Plum", None).insert(&innermost).await.unwrap();
        innermost.commit().await.unwrap();
        assert_eq!(names(&inner).await, ["Chocolate", "Apple", "Pear", "Plum"]);
        inner.rollback().await.unwrap();
    }
    let inner = txn.begin().await.unwrap();
    cake(8, "Fig", None).insert(&inner).await.unwrap();
    inner.commit().await.unwrap();
    txn.commit().await.unwrap();
    assert_eq!(names(&db).await, ["Chocolate", "Apple", "Fig"]);
}

// The error of a commit is the error of the next statement.
#[tokio::test]
async fn commit_error() {
    let db = db().await;
    db.execute_unprepared(
        r#"CREATE TABLE "slice" ("id" INTEGER PRIMARY KEY, "cake_id" INTEGER,
            CONSTRAINT "slice_cake" FOREIGN KEY ("cake_id") REFERENCES "cake" ("id")
            DEFERRABLE INITIALLY DEFERRED)"#,
    )
    .await
    .unwrap();

    let txn = db.begin().await.unwrap();
    txn.execute_unprepared(r#"INSERT INTO "slice" ("id", "cake_id") VALUES (1, 99)"#)
        .await
        .unwrap();
    txn.commit().await.unwrap();

    let err = cake::Entity::find().all(&db).await.unwrap_err();
    assert!(err.to_string().contains("40002"), "{err}");
    let row = db
        .query_one_raw(Statement::from_string(
            DbBackend::MySql,
            r#"SELECT COUNT(*) AS n FROM "slice""#,
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.try_get::<i32>("", "n").unwrap(), 0);
}

#[tokio::test]
async fn errors() {
    let db = db().await;

    let err = db.execute_unprepared("CREATE TABL x").await.unwrap_err();
    assert!(matches!(err, DbErr::Exec(_)), "{err:?}");
    assert!(err.to_string().contains("42601"), "{err}");
    let err = db
        .query_all_raw(Statement::from_string(
            DbBackend::MySql,
            "SELECT * FROM nope",
        ))
        .await
        .unwrap_err();
    assert!(matches!(err, DbErr::Query(_)), "{err:?}");
    assert!(err.to_string().contains("42P01"), "{err}");

    let err = vsql_sea_orm::connect("/nonexistent/dir/x.vsql")
        .await
        .unwrap_err();
    assert!(matches!(err, DbErr::Conn(_)), "{err:?}");
}

// vsql can't give SeaORM the value of an identity column.
#[tokio::test]
async fn identity() {
    let db = vsql_sea_orm::connect(":memory:").await.unwrap();
    db.execute_unprepared(
        r#"CREATE TABLE "numbered" ("id" INTEGER GENERATED BY DEFAULT AS IDENTITY PRIMARY KEY, "name" VARCHAR(10))"#,
    )
    .await
    .unwrap();

    let model = numbered::ActiveModel {
        id: NotSet,
        name: Set(Some("a".to_string())),
    };
    let err = model.insert(&db).await.unwrap_err();
    assert!(matches!(err, DbErr::RecordNotInserted), "{err:?}");

    // A row of defaults.
    let rows = numbered::Entity::insert(numbered::ActiveModel {
        id: NotSet,
        name: NotSet,
    })
    .exec_without_returning(&db)
    .await
    .unwrap();
    assert_eq!(rows, 1);

    let found = numbered::Entity::find()
        .order_by_asc(numbered::Column::Id)
        .all(&db)
        .await
        .unwrap();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].name.as_deref(), Some("a"));
    assert_eq!(found[1].name, None);
}

#[tokio::test]
async fn files_and_connections() {
    let path = std::env::temp_dir().join(format!("vsql-sea-orm-{}.vsql", std::process::id()));
    let _ = std::fs::remove_file(&path);

    let db = vsql_sea_orm::connect(&path).await.unwrap();
    db.execute_unprepared(r#"CREATE TABLE "cake" ("id" INTEGER PRIMARY KEY, "name" VARCHAR(100) NOT NULL, "price" DOUBLE PRECISION)"#)
        .await
        .unwrap();
    cake(1, "Chocolate", None).insert(&db).await.unwrap();

    let conn = vsql::Connection::open(&path).unwrap();
    let other = vsql_sea_orm::from_connection(conn).await.unwrap();
    assert_eq!(names(&other).await, ["Chocolate"]);

    drop(db);
    drop(other);
    let _ = std::fs::remove_file(&path);
}

// A name that vsql folded to upper case is in lower case.
#[tokio::test]
async fn column_names() {
    let db = vsql_sea_orm::connect(":memory:").await.unwrap();
    let row = db
        .query_one_raw(Statement::from_string(
            DbBackend::MySql,
            "SELECT 1 AS x, 2 AS `Y`, 3 AS `Zz`",
        ))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.column_names(), ["Zz", "x", "y"]);
}
