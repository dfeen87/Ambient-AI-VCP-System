// Copyright (c) Don Michael Feeney Jr.
// Licensed under the MIT License.

#[tokio::test]
async fn migration_sql_files_are_postgres_compatible() {
    let db_url = std::env::var("DATABASE_URL")
        .or_else(|_| std::env::var("TEST_DATABASE_URL"))
        .expect("DATABASE_URL or TEST_DATABASE_URL must be set — migration smoke test cannot skip silently");

    use api_server::sqlx;
    let pool = sqlx::PgPool::connect(&db_url)
        .await
        .expect("connect to postgres for migration smoke test");

    api_server::db::migrator()
        .await
        .expect("load migrations directory")
        .run(&pool)
        .await
        .expect("migrations should apply successfully on PostgreSQL");
}
