//! Crawl queue stored in the same Turso database file as the application's
//! own tables.
//!
//! One file holds both the app's `pages` table and the queue's
//! `crawl_tasks` table, so a single backup covers crawl progress too, and
//! both can be inspected with plain SQL. Fetches are simulated (no network).
//!
//! ```sh
//! cargo run -p capp --features turso --example turso_queue [path/to/app.db]
//! ```

use std::{sync::Arc, time::Duration};

use capp::{
    manager::{
        MailboxConfig, ServiceRequest, ServiceStackOptions, build_service_stack,
        spawn_mailbox_runtime,
    },
    queue::{
        AbstractTaskQueue, HasTagKey, JsonSerializer, Task, TaskQueue,
        TursoQueueConfig, TursoRoundRobinTaskQueue,
        turso::{Builder, Connection},
    },
};
use serde::{Deserialize, Serialize};
use tower::{BoxError, ServiceBuilder, service_fn};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Page {
    site: String,
    url: String,
}

impl HasTagKey for Page {
    type TagValue = String;
    fn get_tag_value(&self) -> String {
        self.site.clone()
    }
}

/// The application's own connection to the shared database.
struct App {
    conn: Connection,
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    tracing_subscriber::fmt::init();

    let path = std::env::args().nth(1).unwrap_or_else(|| {
        std::env::temp_dir()
            .join("capp-turso-example.db")
            .to_string_lossy()
            .into_owned()
    });
    let db = Builder::new_local(&path).build().await?;

    // The application's own schema lives next to the queue table.
    let conn = db.connect()?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute(
        "CREATE TABLE IF NOT EXISTS pages (url TEXT PRIMARY KEY, bytes INTEGER)",
        (),
    )
    .await?;

    let queue = TursoRoundRobinTaskQueue::<Page, JsonSerializer>::from_database(
        db.clone(),
        TursoQueueConfig {
            table_prefix: "crawl_".into(),
            // Keep acked rows for a day so job logs can report on them.
            done_retention: Some(Duration::from_secs(24 * 3600)),
            ..Default::default()
        },
    )
    .await?;

    // Work left in flight by a previous run that crashed goes back first.
    let recovered = queue.recover_inflight().await?;
    tracing::info!(recovered, "recovered in-flight tasks");

    for site in ["alpha.test", "beta.test", "gamma.test"] {
        for n in 0..3 {
            queue
                .push(&Task::new(Page {
                    site: site.into(),
                    url: format!("https://{site}/page/{n}"),
                }))
                .await?;
        }
    }

    let queue: AbstractTaskQueue<Page> = Arc::new(queue);
    let ctx = Arc::new(App { conn });

    let inner = ServiceBuilder::new()
        .concurrency_limit(3)
        .service(service_fn(|req: ServiceRequest<Page, App>| async move {
            let page = req.task.payload;
            // Simulated fetch.
            tokio::time::sleep(Duration::from_millis(20)).await;
            req.ctx
                .conn
                .execute(
                    "INSERT OR REPLACE INTO pages (url, bytes) VALUES (?1, ?2)",
                    (page.url.as_str(), page.url.len() as i64),
                )
                .await?;
            tracing::info!(site = %page.site, url = %page.url, "stored page");
            Ok::<(), BoxError>(())
        }));
    let service = build_service_stack(
        inner,
        ServiceStackOptions {
            timeout: Some(Duration::from_secs(5)),
        },
    );

    let runtime = spawn_mailbox_runtime(
        queue,
        ctx.clone(),
        service,
        MailboxConfig {
            stop_when_idle: true,
            ..Default::default()
        },
    );
    runtime.join().await;

    // Everything is plain SQL: report queue depth per state and tag.
    let mut rows = ctx
        .conn
        .query(
            "SELECT state, tag, count(*) FROM crawl_tasks
             GROUP BY state, tag ORDER BY state, tag",
            (),
        )
        .await?;
    println!("queue depth ({path}):");
    while let Some(row) = rows.next().await? {
        let state: String = row.get(0)?;
        let tag: String = row.get(1)?;
        let count: i64 = row.get(2)?;
        println!("  {state:<9} {tag:<11} {count}");
    }
    let mut rows = ctx.conn.query("SELECT count(*) FROM pages", ()).await?;
    if let Some(row) = rows.next().await? {
        println!("pages stored: {}", row.get::<i64>(0)?);
    }
    Ok::<(), BoxError>(())
}
