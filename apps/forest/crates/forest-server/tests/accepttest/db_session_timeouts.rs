use crate::accepttest::fixtures::fixture;

#[tokio::test(flavor = "multi_thread")]
async fn pooled_sessions_carry_the_session_timeouts() -> anyhow::Result<()> {
    let f = fixture().await?;
    let mut conn = f.state.db.acquire().await?;
    let wanted = forest_server::session_timeouts(|var| std::env::var(var).ok())?;

    for (setting, value) in wanted {
        let mut normalise = f.state.db.begin().await?;
        let expected: String = sqlx::query_scalar("SELECT set_config($1, $2, true)")
            .bind(setting)
            .bind(&value)
            .fetch_one(&mut *normalise)
            .await?;
        normalise.rollback().await?;

        let shown: String = sqlx::query_scalar("SELECT current_setting($1)")
            .bind(setting)
            .fetch_one(&mut *conn)
            .await?;
        assert_eq!(shown, expected, "{setting}");
    }
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
async fn the_pool_recovers_after_postgres_kills_an_idle_transaction() -> anyhow::Result<()> {
    let _fixture = fixture().await?;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect_with(forest_server::session_connect_options(&std::env::var(
            "DATABASE_URL",
        )?)?)
        .await?;

    let mut tx = pool.begin().await?;
    sqlx::query("SET LOCAL idle_in_transaction_session_timeout = '200ms'")
        .execute(&mut *tx)
        .await?;
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    let killed = sqlx::query("SELECT 1").execute(&mut *tx).await;
    assert!(killed.is_err(), "the idle transaction outlived its timeout");
    drop(tx);

    let alive: i32 = sqlx::query_scalar("SELECT 1").fetch_one(&pool).await?;
    assert_eq!(alive, 1);
    Ok(())
}
