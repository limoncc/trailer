use std::sync::Arc;
/// Contract tests for the Storage trait.
/// These tests run against both SQLite and PostgreSQL backends
/// to guarantee identical behavior.
use trailer_core::domain::{
    ExploreRow, FigureRow, HistogramRow, MediaRow, MetricQuery, MetricRow, ReportRow,
    RunDashboardRow, RunFilter, RunMeta, SummaryRow, TableRow, TextRow,
};
use trailer_core::storage::Storage;

// ─── SQLite contract ───
#[tokio::test]
async fn sqlite_insert_and_query_metrics() {
    let store = trailer_core::storage::new_sqlite_storage("sqlite::memory:")
        .await
        .expect("failed to open in-memory SQLite");
    run_contract_tests(store).await;
}

// ─── File storage contract(逐步扩展)───

fn file_tmp_dir(name: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("rt_file_{}_{}", std::process::id(), name))
}

async fn file_store(name: &str) -> Arc<dyn Storage> {
    let dir = file_tmp_dir(name);
    let _ = std::fs::remove_dir_all(&dir);
    let store = trailer_core::storage::new_file_storage(dir.to_str().unwrap())
        .await
        .expect("failed to open file storage");
    store
}

fn cleanup(name: &str) {
    let _ = std::fs::remove_dir_all(file_tmp_dir(name));
}

#[tokio::test]
async fn file_storage_runs() {
    let store = file_store("runs").await;

    // upsert + get
    let run = RunMeta {
        run_id: "r1".into(),
        project: "p1".into(),
        group_name: None,
        name: Some("demo".into()),
        state: "running".into(),
        config: serde_json::json!({"lr": 0.01}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: Some(1000.0),
        tags: None,
        owner_id: Some(1),
    };
    store.upsert_run(&run).await.expect("upsert r1");
    let got = store.get_run("r1").await.expect("get r1").expect("found");
    assert_eq!(got.project, "p1");
    assert_eq!(got.config["lr"], 0.01);

    // list:全量 / project 过滤 / owner 过滤
    let all = store
        .list_runs(&RunFilter {
            ..Default::default()
        })
        .await
        .expect("list all");
    assert_eq!(all.len(), 1);
    let by_proj = store
        .list_runs(&RunFilter {
            project: Some("p1".into()),
            ..Default::default()
        })
        .await
        .expect("list p1");
    assert_eq!(by_proj.len(), 1);
    let mine = store
        .list_runs(&RunFilter {
            owner_id: Some(1),
            ..Default::default()
        })
        .await
        .expect("list owner");
    assert_eq!(mine.len(), 1);
    let others = store
        .list_runs(&RunFilter {
            owner_id: Some(2),
            ..Default::default()
        })
        .await
        .expect("list owner2");
    assert!(others.is_empty());

    // upsert 覆盖 + heartbeat
    let mut updated = run.clone();
    updated.state = "finished".into();
    store.upsert_run(&updated).await.expect("upsert updated");
    assert_eq!(
        store
            .get_run("r1")
            .await
            .expect("get upd")
            .expect("found")
            .state,
        "finished"
    );
    store.heartbeat("r1", 2000.0).await.expect("heartbeat");
    assert_eq!(
        store
            .get_run("r1")
            .await
            .expect("get hb")
            .expect("found")
            .heartbeat_at,
        Some(2000.0)
    );

    // delete
    store.delete_run("r1").await.expect("delete");
    assert!(store.get_run("r1").await.expect("get del").is_none());

    cleanup("runs");
}

#[tokio::test]
async fn file_storage_metrics() {
    let store = file_store("metrics").await;

    let run = RunMeta {
        run_id: "m1".into(),
        project: "mp".into(),
        group_name: None,
        name: None,
        state: "running".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: Some(1),
    };
    store.upsert_run(&run).await.expect("upsert run");

    let metrics: Vec<MetricRow> = (0..5)
        .map(|i| MetricRow {
            run_id: "m1".into(),
            step: i,
            wall_time: 1000.0 + i as f64,
            key: "loss".into(),
            context: "train".into(),
            value: 1.0 / (i as f64 + 1.0),
        })
        .collect();
    store
        .insert_metrics(&metrics)
        .await
        .expect("insert metrics");
    store
        .insert_metrics(&[MetricRow {
            run_id: "m1".into(),
            step: 0,
            wall_time: 2000.0,
            key: "acc".into(),
            context: "val".into(),
            value: 0.9,
        }])
        .await
        .expect("insert acc");

    // query:全量 / key / context / after_step
    let all = store
        .query_metrics(&MetricQuery {
            run_id: Some("m1".into()),
            ..Default::default()
        })
        .await
        .expect("query all");
    assert_eq!(all.len(), 6, "5 loss + 1 acc");
    let loss = store
        .query_metrics(&MetricQuery {
            run_id: Some("m1".into()),
            key: Some("loss".into()),
            ..Default::default()
        })
        .await
        .expect("query loss");
    assert_eq!(loss.len(), 5);
    let after = store
        .query_metrics(&MetricQuery {
            run_id: Some("m1".into()),
            key: Some("loss".into()),
            after_step: Some(2),
            ..Default::default()
        })
        .await
        .expect("query after");
    assert_eq!(after.len(), 2, "steps 3,4");
    assert!(after.iter().all(|m| m.step > 2));

    // get_max_step
    assert_eq!(store.get_max_step("m1").await.expect("max step"), Some(4));
    assert_eq!(store.get_max_step("nope").await.expect("max nope"), None);

    // delete_metrics_for_run
    store
        .delete_metrics_for_run("m1")
        .await
        .expect("delete metrics");
    let empty = store
        .query_metrics(&MetricQuery {
            run_id: Some("m1".into()),
            ..Default::default()
        })
        .await
        .expect("query empty");
    assert!(empty.is_empty());

    cleanup("metrics");
}

#[tokio::test]
async fn file_storage_owner_and_summary() {
    let store = file_store("summary").await;

    let run1 = RunMeta {
        run_id: "s1".into(),
        project: "sp".into(),
        group_name: None,
        name: None,
        state: "running".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: Some(7),
    };
    let run2 = RunMeta {
        run_id: "s2".into(),
        project: "sp2".into(),
        group_name: None,
        name: None,
        state: "running".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 2000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: Some(9),
    };
    store.upsert_run(&run1).await.expect("upsert s1");
    store.upsert_run(&run2).await.expect("upsert s2");

    // project owner = 项目下第一个 run 的 owner
    assert_eq!(
        store.get_project_owner("sp").await.expect("owner sp"),
        Some(7)
    );
    assert_eq!(
        store.get_project_owner("sp2").await.expect("owner sp2"),
        Some(9)
    );
    assert_eq!(
        store.get_project_owner("nope").await.expect("owner nope"),
        None
    );

    // summary upsert + get
    let summaries = vec![
        SummaryRow {
            run_id: "s1".into(),
            key: "loss".into(),
            context: "train".into(),
            last: Some(0.5),
            best: Some(0.1),
            best_step: Some(3),
            min_val: Some(0.1),
            max_val: Some(0.9),
            user_val: None,
        },
        SummaryRow {
            run_id: "s1".into(),
            key: "acc".into(),
            context: "val".into(),
            last: Some(0.9),
            best: Some(0.95),
            best_step: Some(4),
            min_val: Some(0.5),
            max_val: Some(0.95),
            user_val: None,
        },
    ];
    store
        .upsert_summary(&summaries)
        .await
        .expect("upsert summary");
    let got = store
        .get_summary(&["s1".into()])
        .await
        .expect("get summary");
    assert_eq!(got.len(), 2);
    assert!(got.iter().any(|s| s.key == "loss" && s.best == Some(0.1)));
    assert!(got.iter().any(|s| s.key == "acc" && s.last == Some(0.9)));

    // 覆写
    store
        .upsert_summary(&[SummaryRow {
            run_id: "s1".into(),
            key: "loss".into(),
            context: "train".into(),
            last: Some(0.6),
            best: Some(0.2),
            best_step: Some(5),
            min_val: Some(0.1),
            max_val: Some(0.9),
            user_val: None,
        }])
        .await
        .expect("re-upsert summary");
    let got = store
        .get_summary(&["s1".into()])
        .await
        .expect("get summary2");
    let loss = got.iter().find(|s| s.key == "loss").expect("loss summary");
    assert_eq!(loss.last, Some(0.6));

    cleanup("summary");
}

#[tokio::test]
async fn file_storage_texts_and_figures() {
    let store = file_store("texts_figs").await;

    let run = RunMeta {
        run_id: "tf1".into(),
        project: "tfp".into(),
        group_name: None,
        name: None,
        state: "running".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: Some(1),
    };
    store.upsert_run(&run).await.expect("upsert run");

    // texts
    store
        .insert_texts(&[
            TextRow {
                run_id: "tf1".into(),
                step: 1,
                name: "chat".into(),
                body: "hello".into(),
            },
            TextRow {
                run_id: "tf1".into(),
                step: 2,
                name: "chat".into(),
                body: "world".into(),
            },
            TextRow {
                run_id: "tf1".into(),
                step: 0,
                name: "other".into(),
                body: "x".into(),
            },
        ])
        .await
        .expect("insert texts");
    let chat = store
        .query_texts("tf1", "chat", None)
        .await
        .expect("query chat");
    assert_eq!(chat.len(), 2);
    assert!(chat.iter().all(|t| t.name == "chat"));
    let after = store
        .query_texts("tf1", "chat", Some(1))
        .await
        .expect("query after");
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].body, "world");

    // figures
    let fig1 = FigureRow {
        run_id: "tf1".into(),
        step: 0,
        name: "loss_curve".into(),
        kind: "g2".into(),
        body: r#"{"type":"line"}"#.into(),
    };
    let fig2 = FigureRow {
        run_id: "tf1".into(),
        step: 1,
        name: "loss_curve".into(),
        kind: "g2".into(),
        body: r#"{"type":"line2"}"#.into(),
    };
    store.insert_figure(&fig1).await.expect("insert fig1");
    store.insert_figure(&fig2).await.expect("insert fig2");
    let figs = store.query_figures("tf1", None).await.expect("query figs");
    assert_eq!(figs.len(), 2);
    let loss = store
        .query_figures("tf1", Some("loss_curve"))
        .await
        .expect("query loss figs");
    assert_eq!(loss.len(), 2);
    let none = store
        .query_figures("tf1", Some("nope"))
        .await
        .expect("query none");
    assert!(none.is_empty());

    cleanup("texts_figs");
}

#[tokio::test]
async fn file_storage_tables_and_media() {
    let store = file_store("tables_media").await;

    let run = RunMeta {
        run_id: "tm1".into(),
        project: "tmp".into(),
        group_name: None,
        name: None,
        state: "running".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: Some(1),
    };
    store.upsert_run(&run).await.expect("upsert run");

    // tables
    let id1 = store
        .insert_table(&TableRow {
            id: None,
            run_id: "tm1".into(),
            step: 0,
            name: "metrics".into(),
            columns: vec!["a".into(), "b".into()],
            data: serde_json::json!([[1, 2], [3, 4]]),
            row_count: 2,
            created_at: 1000.0,
        })
        .await
        .expect("insert table1");
    let id2 = store
        .insert_table(&TableRow {
            id: None,
            run_id: "tm1".into(),
            step: 1,
            name: "metrics".into(),
            columns: vec!["x".into()],
            data: serde_json::json!([[5]]),
            row_count: 1,
            created_at: 2000.0,
        })
        .await
        .expect("insert table2");
    assert_ne!(id1, id2, "ids should differ");
    let tables = store.query_tables("tm1", None).await.expect("query tables");
    assert_eq!(tables.len(), 2);
    let named = store
        .query_tables("tm1", Some("metrics"))
        .await
        .expect("query named");
    assert_eq!(named.len(), 2);
    let by_id = store
        .get_table_by_id(id1)
        .await
        .expect("get table by id")
        .expect("found");
    assert_eq!(by_id.columns, vec!["a".to_string(), "b".to_string()]);

    // media
    let mid1 = store
        .insert_media(&MediaRow {
            id: None,
            run_id: "tm1".into(),
            step: 0,
            name: "img".into(),
            kind: "image".into(),
            ext: "png".into(),
            hash: "h1".into(),
            file_path: "media/tm1/img.png".into(),
            size: 10,
            created_at: 1000.0,
        })
        .await
        .expect("insert media1");
    let mid2 = store
        .insert_media(&MediaRow {
            id: None,
            run_id: "tm1".into(),
            step: 1,
            name: "vid".into(),
            kind: "video".into(),
            ext: "mp4".into(),
            hash: "h2".into(),
            file_path: "media/tm1/vid.mp4".into(),
            size: 20,
            created_at: 2000.0,
        })
        .await
        .expect("insert media2");
    assert_ne!(mid1, mid2);
    let media = store.query_media("tm1", None).await.expect("query media");
    assert_eq!(media.len(), 2);
    let imgs = store
        .query_media("tm1", Some("image"))
        .await
        .expect("query images");
    assert_eq!(imgs.len(), 1);
    assert_eq!(imgs[0].kind, "image");
    let by_id = store
        .get_media_by_id(mid2)
        .await
        .expect("get media by id")
        .expect("found");
    assert_eq!(by_id.kind, "video");

    cleanup("tables_media");
}

#[tokio::test]
async fn file_storage_histograms() {
    let store = file_store("hist").await;

    let run = RunMeta {
        run_id: "h1".into(),
        project: "hp".into(),
        group_name: None,
        name: None,
        state: "running".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: Some(1),
    };
    store.upsert_run(&run).await.expect("upsert run");

    let hist = |step: i64| HistogramRow {
        run_id: "h1".into(),
        step,
        wall_time: 1000.0 + step as f64,
        key: "weight".into(),
        context: "layer0".into(),
        bucket_limits: vec![0.0, 1.0],
        bucket_counts: vec![5, 5],
        min: 0.0,
        max: 1.0,
        num: 10,
        sum: 5.0,
        sum_squares: 3.0,
    };
    store
        .insert_histograms(&[hist(0), hist(1)])
        .await
        .expect("insert hist");
    store
        .insert_histograms(&[HistogramRow {
            run_id: "h1".into(),
            step: 0,
            wall_time: 2000.0,
            key: "bias".into(),
            context: "layer1".into(),
            bucket_limits: vec![0.0, 0.5],
            bucket_counts: vec![2, 8],
            min: 0.0,
            max: 0.5,
            num: 10,
            sum: 3.0,
            sum_squares: 1.0,
        }])
        .await
        .expect("insert bias");

    let all = store
        .query_histograms("h1", None, None)
        .await
        .expect("query all");
    assert_eq!(all.len(), 3);
    let weight = store
        .query_histograms("h1", Some("weight"), None)
        .await
        .expect("query weight");
    assert_eq!(weight.len(), 2);
    let ctx = store
        .query_histograms("h1", Some("weight"), Some("layer0"))
        .await
        .expect("query ctx");
    assert_eq!(ctx.len(), 2);
    let none = store
        .query_histograms("h1", Some("nope"), None)
        .await
        .expect("query none");
    assert!(none.is_empty());

    store
        .delete_histograms_for_run("h1")
        .await
        .expect("delete hist");
    let empty = store
        .query_histograms("h1", None, None)
        .await
        .expect("query empty");
    assert!(empty.is_empty());

    cleanup("hist");
}

#[tokio::test]
async fn file_storage_users_tokens_shares() {
    let store = file_store("auth").await;

    // users
    let u1 = trailer_core::domain::UserRow {
        id: None,
        username: "alice".into(),
        password: "h1".into(),
        role: "experimenter".into(),
        created_at: 1000.0,
        theme: "{}".into(),
    };
    let id1 = store.insert_user(&u1).await.expect("insert alice");
    let u2 = trailer_core::domain::UserRow {
        id: None,
        username: "bob".into(),
        password: "h2".into(),
        role: "experimenter".into(),
        created_at: 1000.0,
        theme: "{}".into(),
    };
    let id2 = store.insert_user(&u2).await.expect("insert bob");
    assert_ne!(id1, id2);
    // 用户名唯一
    assert!(
        store.insert_user(&u1).await.is_err(),
        "duplicate username rejected"
    );

    assert_eq!(
        store
            .get_user_by_username("alice")
            .await
            .expect("get alice")
            .expect("found")
            .id,
        Some(id1)
    );
    assert_eq!(
        store
            .get_user_by_id(id2)
            .await
            .expect("get bob")
            .expect("found")
            .username,
        "bob"
    );
    assert_eq!(
        store
            .list_users(None, None)
            .await
            .expect("list users")
            .len(),
        2
    );

    store
        .update_user_role(id1, "admin")
        .await
        .expect("set role");
    assert_eq!(
        store
            .get_user_by_id(id1)
            .await
            .expect("get")
            .expect("found")
            .role,
        "admin"
    );
    store
        .update_user_password(id1, "newhash")
        .await
        .expect("set pw");
    assert_eq!(
        store
            .get_user_by_id(id1)
            .await
            .expect("get")
            .expect("found")
            .password,
        "newhash"
    );
    store.delete_user(id2).await.expect("delete bob");
    assert!(store.get_user_by_id(id2).await.expect("get").is_none());

    // api_tokens
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    store
        .create_api_token("rt_perm", id1, Some("ci"), None)
        .await
        .expect("create perm");
    store
        .create_api_token("rt_expired", id1, Some("old"), Some(now - 10.0))
        .await
        .expect("create expired");
    assert!(store
        .get_user_by_api_token("rt_perm")
        .await
        .expect("auth perm")
        .is_some());
    assert!(
        store
            .get_user_by_api_token("rt_expired")
            .await
            .expect("auth expired")
            .is_none(),
        "expired rejected"
    );
    let tokens = store.list_api_tokens(id1).await.expect("list tokens");
    assert_eq!(tokens.len(), 2);
    store
        .delete_api_token("rt_expired")
        .await
        .expect("delete token");
    assert!(store
        .get_user_by_api_token("rt_expired")
        .await
        .expect("auth deleted")
        .is_none());

    // shares
    store
        .create_share("st1", "run", "r1", None)
        .await
        .expect("create share");
    store
        .create_share("st2", "run", "r2", Some(now + 100.0))
        .await
        .expect("create share2");
    let got = store
        .get_share("st1")
        .await
        .expect("get share")
        .expect("found");
    assert_eq!(got.0, "run");
    assert_eq!(
        store
            .list_shares(None, None)
            .await
            .expect("list shares")
            .len(),
        2
    );
    store
        .update_share_expiry("st2", Some(now - 5.0))
        .await
        .expect("update expiry");
    assert_eq!(
        store.delete_expired_shares().await.expect("delete expired"),
        1
    );
    assert!(store.get_share("st2").await.expect("get").is_none());
    store.delete_share("st1").await.expect("delete share");
    assert!(store
        .list_shares(None, None)
        .await
        .expect("list")
        .is_empty());

    cleanup("auth");
}

#[tokio::test]
async fn file_storage_reports_and_delete_project() {
    let store = file_store("reports").await;

    let run1 = RunMeta {
        run_id: "rp1".into(),
        project: "rpp".into(),
        group_name: None,
        name: None,
        state: "running".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: Some(1),
    };
    let run2 = RunMeta {
        run_id: "rp2".into(),
        project: "rpp2".into(),
        group_name: None,
        name: None,
        state: "running".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: Some(1),
    };
    store.upsert_run(&run1).await.expect("upsert rp1");
    store.upsert_run(&run2).await.expect("upsert rp2");

    // reports CRUD
    let rid1 = store
        .insert_report(&ReportRow {
            id: None,
            owner_id: None,
            project: "rpp".into(),
            title: "t1".into(),
            body: "b1".into(),
            created_at: 1000.0,
        })
        .await
        .expect("insert r1");
    let rid2 = store
        .insert_report(&ReportRow {
            id: None,
            owner_id: None,
            project: "rpp".into(),
            title: "t2".into(),
            body: "b2".into(),
            created_at: 1000.0,
        })
        .await
        .expect("insert r2");
    assert_ne!(rid1, rid2);
    assert_eq!(
        store
            .list_reports(Some("rpp"), None, None, None)
            .await
            .expect("list proj")
            .len(),
        2
    );
    assert_eq!(
        store
            .list_reports(Some("other"), None, None, None)
            .await
            .expect("list other")
            .len(),
        0
    );
    assert_eq!(
        store
            .get_report(&rid1)
            .await
            .expect("get")
            .expect("found")
            .title,
        "t1"
    );
    store
        .update_report(&rid1, "t1x", "b1x")
        .await
        .expect("update");
    assert_eq!(
        store
            .get_report(&rid1)
            .await
            .expect("get")
            .expect("found")
            .title,
        "t1x"
    );
    store.delete_report(&rid2).await.expect("delete report");
    assert!(store.get_report(&rid2).await.expect("get").is_none());

    // delete_runs_by_project
    let count = store
        .delete_runs_by_project("rpp")
        .await
        .expect("delete project");
    assert_eq!(count, 1, "deleted rp1");
    assert!(store.get_run("rp1").await.expect("get rp1").is_none());
    assert!(
        store.get_run("rp2").await.expect("get rp2").is_some(),
        "other project unaffected"
    );
    assert!(
        store
            .list_reports(Some("rpp"), None, None, None)
            .await
            .expect("list after")
            .is_empty(),
        "project reports cleaned"
    );

    cleanup("reports");
}

/// 文件模式跑完整 contract(与 SQLite 同一套断言)。
#[tokio::test]
async fn file_full_contract() {
    let store = file_store("full").await;
    run_contract_tests(store).await;
    cleanup("full");
}

// ─── Shared test logic ───
async fn run_contract_tests(store: Arc<dyn Storage>) {
    // 1. Create a run
    let run = RunMeta {
        run_id: "test-run-1".into(),
        project: "test".into(),
        group_name: None,
        name: Some("integration test".into()),
        state: "running".into(),
        config: serde_json::json!({"lr": 0.001}),
        env: serde_json::json!({"gpu": "A100"}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: None,
    };
    store.upsert_run(&run).await.expect("upsert_run");

    // 2. Insert + query metrics
    let metrics: Vec<MetricRow> = (0..10)
        .map(|i| MetricRow {
            run_id: "test-run-1".into(),
            step: i,
            wall_time: 1000.0 + i as f64,
            key: "loss".into(),
            context: "train".into(),
            value: 1.0 / (i as f64 + 1.0),
        })
        .collect();
    store
        .insert_metrics(&metrics)
        .await
        .expect("insert_metrics");

    let q = MetricQuery {
        run_id: Some("test-run-1".into()),
        key: Some("loss".into()),
        context: Some("train".into()),
        ..Default::default()
    };
    let result = store.query_metrics(&q).await.expect("query_metrics");
    assert_eq!(result.len(), 10);
    assert_eq!(result[0].step, 0);
    assert_eq!(result[9].step, 9);

    // 3. List + Get + Heartbeat
    let runs = store
        .list_runs(&RunFilter {
            project: Some("test".into()),
            ..Default::default()
        })
        .await
        .expect("list_runs");
    assert_eq!(runs.len(), 1);
    let found = store.get_run("test-run-1").await.expect("get_run");
    assert!(found.is_some());
    store
        .heartbeat("test-run-1", 2000.0)
        .await
        .expect("heartbeat");

    // 3b. Sweep_id 过滤
    let sweep_run = RunMeta {
        run_id: "test-sweep-1".into(),
        project: "test".into(),
        group_name: None,
        name: Some("sweep member".into()),
        state: "finished".into(),
        config: serde_json::json!({"lr": 0.01}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: Some("sweep-a".into()),
        created_at: 3000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: None,
    };
    store
        .upsert_run(&sweep_run)
        .await
        .expect("upsert sweep run");
    let in_sweep = store
        .list_runs(&RunFilter {
            sweep_id: Some("sweep-a".into()),
            ..Default::default()
        })
        .await
        .expect("list by sweep_id");
    assert_eq!(
        in_sweep.len(),
        1,
        "sweep filter should return the sweep member"
    );
    assert_eq!(in_sweep[0].run_id, "test-sweep-1");
    let missing = store
        .list_runs(&RunFilter {
            sweep_id: Some("nope".into()),
            ..Default::default()
        })
        .await
        .expect("list by missing sweep");
    assert!(missing.is_empty(), "unknown sweep_id should return empty");

    // 3c. tags 写入/过滤/聚合(三后端同契约)
    // upsert 一条带 owner 的 run(list_tags owner 过滤用)
    let tag_run = RunMeta {
        run_id: "test-tag-1".into(),
        project: "test".into(),
        group_name: None,
        name: Some("tagged run".into()),
        state: "running".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 4000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: Some(7),
    };
    store.upsert_run(&tag_run).await.expect("upsert tag run");

    // set_run_tags 往返
    store
        .set_run_tags("test-tag-1", &["baseline".into(), "paper".into()])
        .await
        .expect("set_run_tags");
    let got = store
        .get_run("test-tag-1")
        .await
        .expect("get_run")
        .expect("tag run exists");
    assert_eq!(
        got.tags.as_deref(),
        Some(&["baseline".to_string(), "paper".to_string()][..]),
        "tags roundtrip"
    );

    // 全量替换语义(覆盖旧值)
    store
        .set_run_tags("test-tag-1", &["baseline".into()])
        .await
        .expect("overwrite tags");
    let got = store
        .get_run("test-tag-1")
        .await
        .expect("get_run")
        .expect("tag run exists");
    assert_eq!(got.tags.as_deref(), Some(&["baseline".to_string()][..]));

    // 空数组 = 清除全部
    store
        .set_run_tags("test-tag-1", &[])
        .await
        .expect("clear tags");
    let got = store
        .get_run("test-tag-1")
        .await
        .expect("get_run")
        .expect("tag run exists");
    assert!(
        got.tags.as_ref().map_or(true, |t| t.is_empty()),
        "tags should be empty after clearing"
    );

    // 未知 run 静默 Ok(幂等,仿 delete_danmaku)
    store
        .set_run_tags("no-such-run", &["x".into()])
        .await
        .expect("unknown run is a no-op");

    // 给既有 run 打 tags 供过滤断言
    store
        .set_run_tags("test-run-1", &["baseline".into(), "extra".into()])
        .await
        .expect("tags for test-run-1");

    // RunFilter.tags 单 tag 命中
    let hit = store
        .list_runs(&RunFilter {
            tags: Some(vec!["extra".into()]),
            ..Default::default()
        })
        .await
        .expect("list by tag");
    assert_eq!(hit.len(), 1, "single tag filter should hit one run");
    assert_eq!(hit[0].run_id, "test-run-1");

    // 多 tag AND(须同时含 baseline + extra)
    let both = store
        .list_runs(&RunFilter {
            tags: Some(vec!["baseline".into(), "extra".into()]),
            ..Default::default()
        })
        .await
        .expect("list by two tags");
    assert_eq!(both.len(), 1, "AND semantics should require all tags");
    assert_eq!(both[0].run_id, "test-run-1");

    // baseline 此刻只命中 test-run-1(test-sweep-1 的 tags 在 list_tags 段才打)
    let base = store
        .list_runs(&RunFilter {
            tags: Some(vec!["baseline".into()]),
            ..Default::default()
        })
        .await
        .expect("list by baseline");
    assert_eq!(base.len(), 1, "only test-run-1 carries baseline now");

    // 无匹配
    let none = store
        .list_runs(&RunFilter {
            tags: Some(vec!["nope".into()]),
            ..Default::default()
        })
        .await
        .expect("list by unknown tag");
    assert!(none.is_empty(), "unknown tag should return empty");

    // count_runs 与 list_runs 同步
    let n = store
        .count_runs(&RunFilter {
            tags: Some(vec!["baseline".into()]),
            ..Default::default()
        })
        .await
        .expect("count by tag");
    assert_eq!(n, 1, "count_runs should honor tags filter");

    // 与其他过滤条件组合
    let combo = store
        .list_runs(&RunFilter {
            project: Some("test".into()),
            tags: Some(vec!["baseline".into()]),
            ..Default::default()
        })
        .await
        .expect("list by project+tag");
    assert_eq!(combo.len(), 1);

    // list_tags 聚合(project 过滤;count 降序)
    store
        .set_run_tags("test-sweep-1", &["baseline".into(), "extra".into()])
        .await
        .expect("tags for test-sweep-1");
    let tags = store
        .list_tags(Some("test"), None)
        .await
        .expect("list_tags");
    assert_eq!(
        tags,
        vec![("baseline".to_string(), 2), ("extra".to_string(), 2)],
        "aggregate counts, desc by count then asc by name (tie → name asc)"
    );

    // list_tags owner 过滤:owner=7 的 test-tag-1 tags 已清空 → 空
    let mine = store
        .list_tags(Some("test"), Some(7))
        .await
        .expect("list_tags by owner");
    assert!(mine.is_empty(), "owner=7 run has no tags after clearing");

    // 恢复 owner=7 的 tag 验证 owner 过滤命中
    store
        .set_run_tags("test-tag-1", &["mine".into()])
        .await
        .expect("owner tag");
    let mine = store
        .list_tags(Some("test"), Some(7))
        .await
        .expect("list_tags by owner");
    assert_eq!(mine, vec![("mine".to_string(), 1)]);
    let other = store
        .list_tags(Some("test"), Some(8))
        .await
        .expect("list_tags by other owner");
    assert!(other.is_empty(), "owner=8 should not see owner=7 tags");

    // 4. get_max_step
    let max = store
        .get_max_step("test-run-1")
        .await
        .expect("get_max_step");
    assert_eq!(max, Some(9));

    // 4b. Summary upsert + get
    let summaries = vec![SummaryRow {
        run_id: "test-run-1".into(),
        key: "loss".into(),
        context: "train".into(),
        last: Some(0.5),
        best: Some(0.1),
        best_step: Some(3),
        min_val: Some(0.1),
        max_val: Some(0.9),
        user_val: None,
    }];
    store
        .upsert_summary(&summaries)
        .await
        .expect("upsert summary");
    let got = store
        .get_summary(&["test-run-1".into()])
        .await
        .expect("get summary");
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].key, "loss");
    assert_eq!(got[0].last, Some(0.5));
    // 覆写验证 upsert
    store
        .upsert_summary(&[SummaryRow {
            run_id: "test-run-1".into(),
            key: "loss".into(),
            context: "train".into(),
            last: Some(0.6),
            best: Some(0.1),
            best_step: Some(3),
            min_val: Some(0.1),
            max_val: Some(0.9),
            user_val: None,
        }])
        .await
        .expect("re-upsert summary");
    let got = store
        .get_summary(&["test-run-1".into()])
        .await
        .expect("get summary2");
    assert_eq!(got.len(), 1);
    assert_eq!(got[0].last, Some(0.6));

    // 5. Texts
    let texts = vec![
        TextRow {
            run_id: "test-run-1".into(),
            step: 0,
            name: "log".into(),
            body: "epoch 0".into(),
        },
        TextRow {
            run_id: "test-run-1".into(),
            step: 1,
            name: "log".into(),
            body: "epoch 1".into(),
        },
    ];
    store.insert_texts(&texts).await.expect("insert_texts");
    let got = store
        .query_texts("test-run-1", "log", None)
        .await
        .expect("query_texts");
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].body, "epoch 0");

    // 6. Figures
    let fig = FigureRow {
        run_id: "test-run-1".into(),
        step: 0,
        name: "curve".into(),
        kind: "png".into(),
        body: "data".into(),
    };
    store.insert_figure(&fig).await.expect("insert_figure");
    let g2 = FigureRow {
        run_id: "test-run-1".into(),
        step: 1,
        name: "spec".into(),
        kind: "g2".into(),
        body: "{}".into(),
    };
    store.insert_figure(&g2).await.expect("insert_figure g2");
    let figs = store
        .query_figures("test-run-1", None)
        .await
        .expect("query_figures");
    assert_eq!(figs.len(), 2);
    let named = store
        .query_figures("test-run-1", Some("curve"))
        .await
        .expect("query_figures by name");
    assert_eq!(named.len(), 1);

    // 7. Tables
    let table = TableRow {
        id: None,
        run_id: "test-run-1".into(),
        step: 0,
        name: "results".into(),
        columns: vec!["epoch".into(), "loss".into()],
        data: serde_json::json!([[0, 0.5], [1, 0.3]]),
        row_count: 2,
        created_at: 1000.0,
    };
    let tid = store.insert_table(&table).await.expect("insert_table");
    assert!(tid > 0);
    let tables = store
        .query_tables("test-run-1", None)
        .await
        .expect("query_tables");
    assert_eq!(tables.len(), 1);
    let by_id = store.get_table_by_id(tid).await.expect("get_table_by_id");
    assert!(by_id.is_some());
    assert_eq!(by_id.unwrap().row_count, 2);

    // 8. Media
    let media = MediaRow {
        id: None,
        run_id: "test-run-1".into(),
        step: 0,
        name: "img".into(),
        kind: "image".into(),
        ext: "png".into(),
        hash: "abc".into(),
        file_path: "img.png".into(),
        size: 100,
        created_at: 1000.0,
    };
    let mid = store.insert_media(&media).await.expect("insert_media");
    assert!(mid > 0);
    let all_media = store
        .query_media("test-run-1", None)
        .await
        .expect("query_media");
    assert_eq!(all_media.len(), 1);
    let by_mid = store.get_media_by_id(mid).await.expect("get_media_by_id");
    assert!(by_mid.is_some());
    assert_eq!(by_mid.unwrap().kind, "image");

    // 9. Reports
    let report = ReportRow {
        id: None,
        owner_id: None,
        project: "test".into(),
        title: "Summary".into(),
        body: "# Results".into(),
        created_at: 1000.0,
    };
    let rid = store.insert_report(&report).await.expect("insert_report");
    assert!(rid.starts_with("report_"));
    let reports = store
        .list_reports(Some("test"), None, None, None)
        .await
        .expect("list_reports");
    assert_eq!(reports.len(), 1);
    let by_rid = store.get_report(&rid).await.expect("get_report");
    assert!(by_rid.is_some());
    assert_eq!(by_rid.unwrap().title, "Summary");

    // 10. Histograms
    let histograms: Vec<HistogramRow> = (0..5)
        .map(|i| HistogramRow {
            run_id: "test-run-1".into(),
            step: i,
            wall_time: 1000.0 + i as f64,
            key: "weights".into(),
            context: "layer1".into(),
            bucket_limits: vec![-1.0, -0.5, 0.0, 0.5, 1.0],
            bucket_counts: vec![1, 3, 5, 2, 0],
            min: -0.8,
            max: 0.9,
            num: 11,
            sum: 0.5,
            sum_squares: 0.75,
        })
        .collect();
    store
        .insert_histograms(&histograms)
        .await
        .expect("insert_histograms");

    let hq = store
        .query_histograms("test-run-1", Some("weights"), Some("layer1"))
        .await
        .expect("query_histograms");
    assert_eq!(hq.len(), 5);
    assert_eq!(hq[0].step, 0);
    assert_eq!(hq[0].bucket_limits.len(), 5);
    assert_eq!(hq[0].bucket_counts.len(), 5);

    // Histogram delete
    store
        .delete_histograms_for_run("test-run-1")
        .await
        .expect("delete_histograms_for_run");
    let empty_hq = store
        .query_histograms("test-run-1", None, None)
        .await
        .expect("query_histograms after delete");
    assert!(empty_hq.is_empty());

    // 11. Summary
    // (summary methods are used in the tap, test basic read)
    let _empty = store
        .get_summary(&["test-run-1".into()])
        .await
        .expect("get_summary");
    // may be empty since we didn't go through the tap pipeline

    // 12. Owner isolation (无共享:experimenter 只见自己拥有的 run)
    let run_u1 = RunMeta {
        run_id: "own-u1".into(),
        project: "p1".into(),
        group_name: None,
        name: None,
        state: "running".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1100.0,
        heartbeat_at: None,
        tags: None,
        owner_id: Some(1),
    };
    let run_u2 = RunMeta {
        run_id: "own-u2".into(),
        project: "p2".into(),
        group_name: None,
        name: None,
        state: "running".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1200.0,
        heartbeat_at: None,
        tags: None,
        owner_id: Some(2),
    };
    store.upsert_run(&run_u1).await.expect("upsert u1");
    store.upsert_run(&run_u2).await.expect("upsert u2");

    // 默认(owner_id=None)看全部
    let all = store
        .list_runs(&RunFilter {
            ..Default::default()
        })
        .await
        .expect("list all");
    assert!(all.len() >= 2, "expected at least the 2 owned runs");

    // owner 过滤:user1 只看自己的 run
    let mine = store
        .list_runs(&RunFilter {
            owner_id: Some(1),
            ..Default::default()
        })
        .await
        .expect("list u1");
    assert!(!mine.is_empty());
    assert!(
        mine.iter().all(|r| r.owner_id == Some(1)),
        "u1 sees only own runs"
    );
    // user1 看不到 user2 的 run
    assert!(
        !mine.iter().any(|r| r.run_id == "own-u2"),
        "u1 cannot see others' runs"
    );

    // user2 只能看到自己的 run
    let u2_view = store
        .list_runs(&RunFilter {
            owner_id: Some(2),
            ..Default::default()
        })
        .await
        .expect("list u2");
    assert!(
        u2_view.iter().all(|r| r.owner_id == Some(2)),
        "u2 sees only own runs"
    );

    // 项目 owner 由 runs 推导:p1 的第一个 run 的 owner 是 user1
    assert_eq!(
        store.get_project_owner("p1").await.expect("owner p1"),
        Some(1)
    );
    assert_eq!(
        store.get_project_owner("p2").await.expect("owner p2"),
        Some(2)
    );
    assert_eq!(
        store.get_project_owner("nope").await.expect("owner nope"),
        None
    );

    // 13. Share token CRUD
    store
        .create_share("tok1", "run", "r1", Some(9999.0))
        .await
        .expect("create share tok1");
    store
        .create_share("tok2", "run", "r2", None)
        .await
        .expect("create share tok2");

    // list
    let shares = store.list_shares(None, None).await.expect("list shares");
    assert!(shares.iter().any(|s| s.token == "tok1"
        && s.resource_type == "run"
        && s.resource_id == "r1"
        && s.expires_at == Some(9999.0)));
    assert!(
        shares
            .iter()
            .any(|s| s.token == "tok2" && s.expires_at.is_none()),
        "tok2 has no expiry"
    );

    // update expiry(改周期)
    store
        .update_share_expiry("tok2", Some(1234.0))
        .await
        .expect("update expiry");
    let shares = store
        .list_shares(None, None)
        .await
        .expect("list shares after update");
    assert!(shares
        .iter()
        .any(|s| s.token == "tok2" && s.expires_at == Some(1234.0)));

    // get_share 仍可用
    let got = store.get_share("tok1").await.expect("get share");
    assert!(got.is_some());

    // delete(撤销)
    store.delete_share("tok1").await.expect("delete share");
    let shares = store
        .list_shares(None, None)
        .await
        .expect("list shares after delete");
    assert!(!shares.iter().any(|s| s.token == "tok1"), "tok1 deleted");
    assert!(store
        .get_share("tok1")
        .await
        .expect("get deleted")
        .is_none());

    // 14. API tokens CRUD + 认证查询
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs_f64();
    // 插入一个用户作为 token 归属
    let tu = trailer_core::domain::UserRow {
        id: None,
        username: "token_user".into(),
        password: "pw".into(),
        role: "experimenter".into(),
        created_at: 0.0,
        theme: "{}".into(),
    };
    let tuid = store.insert_user(&tu).await.expect("insert token user");
    store
        .create_api_token("rt_perm", tuid, Some("login"), None)
        .await
        .expect("create perm token");
    store
        .create_api_token("rt_short", tuid, Some("ci"), Some(now + 100.0))
        .await
        .expect("create short token");
    store
        .create_api_token("rt_expired", tuid, Some("old"), Some(now - 10.0))
        .await
        .expect("create expired token");

    // list:只列出该用户
    let tokens = store.list_api_tokens(tuid).await.expect("list tokens");
    assert!(tokens
        .iter()
        .any(|t| t.token == "rt_perm" && t.expires_at.is_none()));
    assert!(tokens
        .iter()
        .any(|t| t.token == "rt_short" && t.name.as_deref() == Some("ci")));
    assert!(!tokens.iter().any(|t| t.user_id != tuid));

    // get_user_by_api_token:永久/有效 → Some;过期 → None;不存在 → None
    let u = store
        .get_user_by_api_token("rt_perm")
        .await
        .expect("auth perm")
        .expect("perm valid");
    assert_eq!(u.username, "token_user");
    assert!(store
        .get_user_by_api_token("rt_short")
        .await
        .expect("auth short")
        .is_some());
    assert!(
        store
            .get_user_by_api_token("rt_expired")
            .await
            .expect("auth expired")
            .is_none(),
        "expired rejected"
    );
    assert!(store
        .get_user_by_api_token("rt_nope")
        .await
        .expect("auth nope")
        .is_none());

    // update expiry:rt_perm 永久 → 设 1 天后
    store
        .update_api_token_expiry("rt_perm", Some(now + 86400.0))
        .await
        .expect("update expiry");
    assert!(store
        .get_user_by_api_token("rt_perm")
        .await
        .expect("auth after update")
        .is_some());

    // delete:删除后认证失败
    store
        .delete_api_token("rt_perm")
        .await
        .expect("delete token");
    assert!(store
        .get_user_by_api_token("rt_perm")
        .await
        .expect("auth deleted")
        .is_none());

    // ── Explore CRUD ──
    let exp = ExploreRow {
        id: None,
        owner_id: 1,
        project: "test".into(),
        title: "scaling law".into(),
        description: "log-log".into(),
        run_ids: "[\"r1\"]".into(),
        config: "{}".into(),
        created_at: 1000.0,
        updated_at: 1000.0,
    };
    let eid = store.insert_explore(&exp).await.expect("insert explore");
    assert!(eid.starts_with("explore_"));
    let got = store.get_explore(&eid).await.expect("get explore").unwrap();
    assert_eq!(got.title, "scaling law");
    assert_eq!(got.run_ids, "[\"r1\"]");
    assert_eq!(got.owner_id, 1);

    // 按 owner 隔离:owner 2 看不到,owner 0(admin)看全部
    let mine = store
        .list_explores(1, None, None, None)
        .await
        .expect("list owner 1");
    assert_eq!(mine.len(), 1);
    assert!(store
        .list_explores(2, None, None, None)
        .await
        .expect("list owner 2")
        .is_empty());
    assert!(
        store
            .list_explores(0, None, None, None)
            .await
            .expect("list all")
            .len()
            >= 1
    );

    // 按 project 过滤
    assert_eq!(
        store
            .list_explores(0, Some("test"), None, None)
            .await
            .expect("list by project")
            .len(),
        1
    );
    assert!(store
        .list_explores(0, Some("nope"), None, None)
        .await
        .expect("list missing project")
        .is_empty());

    // update
    store
        .update_explore(&eid, "scaling v2", "desc2", "[\"r1\",\"r2\"]", "{}")
        .await
        .expect("update explore");
    let got = store
        .get_explore(&eid)
        .await
        .expect("get explore2")
        .unwrap();
    assert_eq!(got.title, "scaling v2");
    assert_eq!(got.run_ids, "[\"r1\",\"r2\"]");

    // delete
    store.delete_explore(&eid).await.expect("delete explore");
    assert!(store
        .get_explore(&eid)
        .await
        .expect("get explore3")
        .is_none());

    // ── Run dashboard CRUD ──
    let dash = RunDashboardRow {
        id: None,
        run_id: "r1".into(),
        title: "overview".into(),
        layout: "{\"version\":1,\"widgets\":[]}".into(),
        created_at: 2000.0,
        updated_at: 2000.0,
    };
    let did = store
        .insert_run_dashboard(&dash)
        .await
        .expect("insert dash");
    assert!(did.starts_with("dash_"));
    let got = store
        .get_run_dashboard(&did)
        .await
        .expect("get dash")
        .unwrap();
    assert_eq!(got.run_id, "r1");
    assert_eq!(got.title, "overview");

    // 按 run 隔离 + created_at 排序
    store
        .insert_run_dashboard(&RunDashboardRow {
            id: None,
            run_id: "r2".into(),
            title: "other run".into(),
            layout: "{}".into(),
            created_at: 2000.0,
            updated_at: 2000.0,
        })
        .await
        .expect("insert dash r2");
    store
        .insert_run_dashboard(&RunDashboardRow {
            id: None,
            run_id: "r1".into(),
            title: "second".into(),
            layout: "{}".into(),
            created_at: 2001.0,
            updated_at: 2001.0,
        })
        .await
        .expect("insert dash r1 second");
    let r1_dashes = store
        .list_run_dashboards("r1")
        .await
        .expect("list r1 dashes");
    assert_eq!(r1_dashes.len(), 2);
    assert_eq!(r1_dashes[0].title, "overview");
    assert_eq!(r1_dashes[1].title, "second");
    assert!(store
        .list_run_dashboards("r_missing")
        .await
        .expect("list missing run")
        .is_empty());

    // update
    store
        .update_run_dashboard(&did, "overview v2", "{\"version\":1,\"widgets\":[1]}")
        .await
        .expect("update dash");
    let got = store
        .get_run_dashboard(&did)
        .await
        .expect("get dash2")
        .unwrap();
    assert_eq!(got.title, "overview v2");
    assert_eq!(got.layout, "{\"version\":1,\"widgets\":[1]}");
    assert!(got.updated_at >= 2000.0);

    // delete
    store.delete_run_dashboard(&did).await.expect("delete dash");
    assert!(store
        .get_run_dashboard(&did)
        .await
        .expect("get dash3")
        .is_none());

    // 17. Danmaku insert / pagination / count / delete_run cascade
    let dm_run = RunMeta {
        run_id: "danmaku-run-1".into(),
        project: "test".into(),
        group_name: None,
        name: Some("danmaku".into()),
        state: "finished".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 4000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: None,
    };
    store.upsert_run(&dm_run).await.expect("upsert dm run");

    let mut dm_ids = Vec::new();
    for i in 0..3 {
        let id = store
            .insert_danmaku(&trailer_core::domain::DanmakuMessage {
                id: None,
                run_id: "danmaku-run-1".into(),
                nickname: format!("user{i}"),
                content: format!("msg{i}"),
                color: if i == 0 { "red".into() } else { String::new() },
                client_id: format!("c{i}"),
                created_at: 4000.0 + i as f64,
            })
            .await
            .expect("insert danmaku");
        dm_ids.push(id);
    }
    assert!(
        dm_ids[0] < dm_ids[1] && dm_ids[1] < dm_ids[2],
        "ids ascending"
    );

    // latest N:最后 2 条,升序
    let latest = store
        .list_danmaku("danmaku-run-1", None, None, 2)
        .await
        .expect("list latest");
    assert_eq!(latest.len(), 2);
    assert_eq!(latest[0].content, "msg1");
    assert_eq!(latest[1].content, "msg2");

    // since_id:增量
    let inc = store
        .list_danmaku("danmaku-run-1", None, Some(dm_ids[0]), 10)
        .await
        .expect("list since");
    assert_eq!(inc.len(), 2);
    assert_eq!(inc[0].content, "msg1");
    assert_eq!(inc[1].content, "msg2");

    // before_id:向上翻页
    let older = store
        .list_danmaku("danmaku-run-1", Some(dm_ids[2]), None, 1)
        .await
        .expect("list before");
    assert_eq!(older.len(), 1);
    assert_eq!(older[0].content, "msg1");

    // count
    assert_eq!(
        store.count_danmaku("danmaku-run-1").await.expect("count"),
        3
    );

    // color 往返:首条 red,其余默认空串(跟随主题)
    let all = store
        .list_danmaku("danmaku-run-1", None, None, 10)
        .await
        .expect("list all for color");
    assert_eq!(all[0].content, "msg0");
    assert_eq!(all[0].color, "red");
    assert_eq!(all[1].color, "");

    // 单条删除(双条件 run_id+id):删中间一条,幂等再删成功
    store
        .delete_danmaku("danmaku-run-1", dm_ids[1])
        .await
        .expect("delete one danmaku");
    let after_del = store
        .list_danmaku("danmaku-run-1", None, None, 10)
        .await
        .expect("list after single delete");
    assert_eq!(after_del.len(), 2);
    assert_eq!(after_del[0].content, "msg0");
    assert_eq!(after_del[1].content, "msg2");
    assert_eq!(
        store.count_danmaku("danmaku-run-1").await.expect("count"),
        2
    );
    // 跨 run 条件:错误 run_id 不删
    store
        .delete_danmaku("other-run", dm_ids[0])
        .await
        .expect("delete with wrong run is idempotent no-op");
    assert_eq!(
        store.count_danmaku("danmaku-run-1").await.expect("count2"),
        2
    );
    // 幂等:再删同一条仍 Ok
    store
        .delete_danmaku("danmaku-run-1", dm_ids[1])
        .await
        .expect("idempotent delete");

    // delete_run 级联
    store
        .delete_run("danmaku-run-1")
        .await
        .expect("delete dm run");
    assert!(store
        .list_danmaku("danmaku-run-1", None, None, 10)
        .await
        .expect("list after delete")
        .is_empty());
    assert_eq!(
        store
            .count_danmaku("danmaku-run-1")
            .await
            .expect("count after delete"),
        0
    );
}

// ─── PostgreSQL contract (runs when --features pg is enabled) ───
#[cfg(feature = "pg")]
#[tokio::test]
async fn pg_insert_and_query_metrics() {
    let url = std::env::var("TRAILER_PG_URL")
        .unwrap_or_else(|_| "postgres://trailer:trailer@127.0.0.1:5432/trailer_test".into());

    // Clean state: drop all tables
    let pgpool = sqlx::PgPool::connect(&url).await.expect("PG connect");
    let _ = sqlx::query("DROP TABLE IF EXISTS metrics, runs, run_summary, artifacts, figures, texts, tables, media, reports, histograms, shares, api_tokens, trailer_users, explores, run_dashboards, danmaku_messages CASCADE")
        .execute(&pgpool)
        .await;
    pgpool.close().await;

    let store = trailer_core::storage::new_pg_storage(&url)
        .await
        .expect("failed to open PG");

    run_contract_tests(store).await;
}

// ─── stride 采样(bounds + 取模替代窗口函数)的行为契约 ───
#[tokio::test]
async fn sqlite_metrics_stride_sampling() {
    let store = trailer_core::storage::new_sqlite_storage("sqlite::memory:")
        .await
        .expect("open in-memory sqlite");
    let rows: Vec<MetricRow> = (0..100)
        .map(|i| MetricRow {
            run_id: "big".into(),
            step: i,
            wall_time: 1000.0 + i as f64,
            key: "loss".into(),
            context: "train".into(),
            value: 1.0 / (i as f64 + 1.0),
        })
        .collect();
    store.insert_metrics(&rows).await.expect("insert");

    // 100 点采样到 10:stride=ceil(100/10)=10 → 0,10,…,90 + 强制保尾 99
    let q = MetricQuery {
        run_id: Some("big".into()),
        max_points: Some(10),
        ..Default::default()
    };
    let got = store.query_metrics(&q).await.expect("query");
    let steps: Vec<i64> = got.iter().map(|r| r.step).collect();
    assert_eq!(steps.first(), Some(&0), "首点保留");
    assert!(steps.contains(&99), "尾点强制保留");
    assert!(
        steps.len() <= 11,
        "采样数不超过 max_points+1(保尾), got {}",
        steps.len()
    );
    assert!(steps.windows(2).all(|w| w[0] < w[1]), "step 严格递增");
    assert!(got.iter().all(|r| r.key == "loss" && r.context == "train"));

    // 点数 ≤ max_points 时全量
    let all = store
        .query_metrics(&MetricQuery {
            run_id: Some("big".into()),
            ..Default::default()
        })
        .await
        .expect("query all");
    assert_eq!(all.len(), 100);

    // 指定 key 采样不影响其他分区;after_step 与采样叠加
    let after = store
        .query_metrics(&MetricQuery {
            run_id: Some("big".into()),
            after_step: Some(85),
            max_points: Some(10),
            ..Default::default()
        })
        .await
        .expect("query after");
    assert!(after.iter().all(|r| r.step > 85), "after_step 过滤");
    assert_eq!(after.last().map(|r| r.step), Some(99), "增量也保尾");
}

// ─── truncate_after_step (checkpoint resume) ───

/// 截断续训共享契约:run 训练到 84 步,从 50 步 checkpoint 截断。
/// 保留 step <= 50 的全部时序数据,删除 step > 50 的
/// (metrics/histograms/texts/figures/tables/media),并重算 run_summary:
/// last/best/best_step/min/max 只反映保留区间;user_val 保留不动。
/// best 方向与 SummaryTap 同源:config.metric_directions > 命名约定 > minimize。
async fn contract_truncate_after_step(store: Arc<dyn Storage>) {
    let run = RunMeta {
        run_id: "rt1".into(),
        project: "pt".into(),
        group_name: None,
        name: Some("resume-demo".into()),
        state: "finished".into(),
        config: serde_json::json!({"metric_directions": {"score": "max"}}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: Some(2000.0),
        tags: None,
        owner_id: Some(1),
    };
    store.upsert_run(&run).await.expect("upsert run");

    // metrics: step 0..=84 —— loss 随 step 上升(minimize),score 也上升(maximize)
    let mut rows = Vec::new();
    for s in 0..=84i64 {
        rows.push(MetricRow {
            run_id: "rt1".into(),
            step: s,
            wall_time: 1000.0 + s as f64,
            key: "loss".into(),
            context: "".into(),
            value: s as f64 * 0.01,
        });
        rows.push(MetricRow {
            run_id: "rt1".into(),
            step: s,
            wall_time: 1000.0 + s as f64,
            key: "score".into(),
            context: "".into(),
            value: s as f64 * 0.001,
        });
    }
    store.insert_metrics(&rows).await.expect("insert metrics");

    // 其他五类时序数据:step 10(应保留)与 step 60(应删除)
    let hist = |step: i64| HistogramRow {
        run_id: "rt1".into(),
        step,
        wall_time: 1000.0 + step as f64,
        key: "weight".into(),
        context: "layer0".into(),
        bucket_limits: vec![0.0, 1.0],
        bucket_counts: vec![5, 5],
        min: 0.0,
        max: 1.0,
        num: 10,
        sum: 5.0,
        sum_squares: 3.0,
    };
    store
        .insert_histograms(&[hist(10), hist(60)])
        .await
        .expect("insert histograms");
    for s in [10i64, 60] {
        store
            .insert_texts(&[TextRow {
                run_id: "rt1".into(),
                step: s,
                name: "note".into(),
                body: format!("step {}", s),
            }])
            .await
            .expect("insert text");
        store
            .insert_figure(&FigureRow {
                run_id: "rt1".into(),
                step: s,
                name: "fig".into(),
                kind: "png".into(),
                body: "aGk=".into(),
            })
            .await
            .expect("insert figure");
        store
            .insert_table(&TableRow {
                id: None,
                run_id: "rt1".into(),
                step: s,
                name: "tbl".into(),
                columns: vec!["a".into()],
                data: serde_json::json!([[1]]),
                row_count: 1,
                created_at: 1000.0 + s as f64,
            })
            .await
            .expect("insert table");
        store
            .insert_media(&MediaRow {
                id: None,
                run_id: "rt1".into(),
                step: s,
                name: format!("img{}", s),
                kind: "image".into(),
                ext: "png".into(),
                hash: format!("h{}", s),
                file_path: format!("media/rt1/img{}.png", s),
                size: 10,
                created_at: 1000.0 + s as f64,
            })
            .await
            .expect("insert media");
    }

    // 旧 summary(模拟已训到 84 的统计)+ 手工 user_val
    store
        .upsert_summary(&[
            SummaryRow {
                run_id: "rt1".into(),
                key: "loss".into(),
                context: "".into(),
                last: Some(0.84),
                best: Some(0.0),
                best_step: Some(0),
                min_val: Some(0.0),
                max_val: Some(0.84),
                user_val: Some(0.5),
            },
            SummaryRow {
                run_id: "rt1".into(),
                key: "score".into(),
                context: "".into(),
                last: Some(0.084),
                best: Some(0.084),
                best_step: Some(84),
                min_val: Some(0.0),
                max_val: Some(0.084),
                user_val: None,
            },
        ])
        .await
        .expect("seed summary");

    // ── truncate: 保留 <= 50 ──
    store
        .truncate_after_step("rt1", 50)
        .await
        .expect("truncate_after_step");

    // metrics 只剩 <=50,每 key 恰好 51 点
    let left = store
        .query_metrics(&MetricQuery {
            run_id: Some("rt1".into()),
            max_points: Some(10_000),
            ..Default::default()
        })
        .await
        .expect("query metrics after truncate");
    assert_eq!(left.len(), 102, "metrics 应剩 51 步 × 2 key");
    assert!(left.iter().all(|r| r.step <= 50), "不应残留 step > 50");
    assert_eq!(
        store.get_max_step("rt1").await.expect("max step"),
        Some(50),
        "get_max_step 应回落到最后保留步"
    );

    // histograms / texts / figures / tables / media:step 10 保留,60 删除
    let h = store
        .query_histograms("rt1", None, None)
        .await
        .expect("query histograms");
    assert_eq!(h.len(), 1, "histogram 60 应删");
    assert_eq!(h[0].step, 10);
    let t = store
        .query_texts("rt1", "note", None)
        .await
        .expect("query texts");
    assert_eq!(t.len(), 1, "text 60 应删");
    assert_eq!(t[0].step, 10);
    let f = store
        .query_figures("rt1", None)
        .await
        .expect("query figures");
    assert_eq!(f.len(), 1, "figure 60 应删");
    assert_eq!(f[0].step, 10);
    let tm = store.query_tables("rt1", None).await.expect("query tables");
    assert_eq!(tm.len(), 1, "table 60 应删");
    assert_eq!(tm[0].step, 10);
    let md = store.query_media("rt1", None).await.expect("query media");
    assert_eq!(md.len(), 1, "media 60 应删");
    assert_eq!(md[0].step, 10);

    // summary 重算(只反映 <=50 的数据),user_val 保留
    let sums = store
        .get_summary(&["rt1".into()])
        .await
        .expect("get summary");
    let loss = sums
        .iter()
        .find(|s| s.key == "loss" && s.context == "")
        .expect("loss summary");
    assert!(
        (loss.last.unwrap() - 0.5).abs() < 1e-9,
        "last 应为 step50 的值, got {:?}",
        loss.last
    );
    assert_eq!(loss.best_step, Some(0), "loss(minimize) best 应回到 0");
    assert_eq!(loss.min_val, Some(0.0));
    assert!(
        (loss.max_val.unwrap() - 0.5).abs() < 1e-9,
        "max_val 不应含已删的 51..84, got {:?}",
        loss.max_val
    );
    assert_eq!(loss.user_val, Some(0.5), "user_val 应保留不动");
    let score = sums
        .iter()
        .find(|s| s.key == "score" && s.context == "")
        .expect("score summary");
    assert_eq!(
        score.best_step,
        Some(50),
        "score(maximize) best 应为保留区间的最大点 50"
    );
    assert!(
        (score.best.unwrap() - 0.05).abs() < 1e-9,
        "best 不应是已删的 step84 值, got {:?}",
        score.best
    );
    assert_eq!(
        score.last.as_ref().map(|v| (v * 1000.0).round() as i64),
        Some(50)
    );
}

/// metrics 全部被删光(keep_step < 最小 step)时,run_summary 应被清空而不是留陈旧行。
async fn contract_truncate_clears_summary_when_empty(store: Arc<dyn Storage>) {
    let run = RunMeta {
        run_id: "rt2".into(),
        project: "pt".into(),
        group_name: None,
        name: None,
        state: "finished".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: Some(1),
    };
    store.upsert_run(&run).await.expect("upsert rt2");
    store
        .insert_metrics(&[MetricRow {
            run_id: "rt2".into(),
            step: 10,
            wall_time: 1000.0,
            key: "loss".into(),
            context: "".into(),
            value: 1.0,
        }])
        .await
        .expect("insert rt2 metrics");
    store
        .upsert_summary(&[SummaryRow {
            run_id: "rt2".into(),
            key: "loss".into(),
            context: "".into(),
            last: Some(1.0),
            best: Some(1.0),
            best_step: Some(10),
            min_val: Some(1.0),
            max_val: Some(1.0),
            user_val: None,
        }])
        .await
        .expect("seed rt2 summary");

    store
        .truncate_after_step("rt2", 0)
        .await
        .expect("truncate rt2");
    assert_eq!(store.get_max_step("rt2").await.unwrap(), None);
    let sums = store
        .get_summary(&["rt2".into()])
        .await
        .expect("get rt2 summary");
    assert!(
        sums.is_empty(),
        "数据删光后 run_summary 不应残留陈旧行, got {:?}",
        sums
    );
}

#[tokio::test]
async fn sqlite_truncate_after_step() {
    let store = trailer_core::storage::new_sqlite_storage("sqlite::memory:")
        .await
        .expect("failed to open in-memory SQLite");
    contract_truncate_after_step(store).await;
}

#[tokio::test]
async fn sqlite_truncate_clears_summary_when_empty() {
    let store = trailer_core::storage::new_sqlite_storage("sqlite::memory:")
        .await
        .expect("failed to open in-memory SQLite");
    contract_truncate_clears_summary_when_empty(store).await;
}

#[tokio::test]
async fn file_truncate_after_step() {
    let store = file_store("trunc").await;
    contract_truncate_after_step(store).await;
    cleanup("trunc");
}

#[tokio::test]
async fn file_truncate_clears_summary_when_empty() {
    let store = file_store("trunc2").await;
    contract_truncate_clears_summary_when_empty(store).await;
    cleanup("trunc2");
}

// ─── metrics 同 step upsert(last-write-wins,resume 重写语义,三后端契约) ───
async fn contract_metrics_upsert(store: Arc<dyn Storage>) {
    let run = RunMeta {
        run_id: "up1".into(),
        project: "up".into(),
        group_name: None,
        name: None,
        state: "running".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: None,
    };
    store.upsert_run(&run).await.expect("upsert run");

    fn mk(step: i64, value: f64, wall: f64) -> MetricRow {
        MetricRow {
            run_id: "up1".into(),
            step,
            wall_time: wall,
            key: "loss".into(),
            context: "train".into(),
            value,
        }
    }

    // 首轮写入 steps 0..4(崩溃尝试)
    let first: Vec<MetricRow> = (0..5)
        .map(|i| mk(i, 1.0 - i as f64 * 0.1, 1000.0 + i as f64))
        .collect();
    store.insert_metrics(&first).await.expect("first insert");

    // resume 重写 steps 2..4:同 step 新值 + 新 wall_time → 必须覆盖而非追加
    let rewrite: Vec<MetricRow> = (2..5).map(|i| mk(i, 0.5, 2000.0 + i as f64)).collect();
    store
        .insert_metrics(&rewrite)
        .await
        .expect("rewrite insert");

    let got = store
        .query_metrics(&MetricQuery {
            run_id: Some("up1".into()),
            key: Some("loss".into()),
            context: Some("train".into()),
            ..Default::default()
        })
        .await
        .expect("query");
    assert_eq!(
        got.len(),
        5,
        "同 step 重写必须覆盖而非追加(5 行而非 8 行), got steps {:?}",
        got.iter().map(|r| r.step).collect::<Vec<_>>()
    );
    for r in &got {
        if r.step >= 2 {
            assert!(
                (r.value - 0.5).abs() < 1e-9,
                "step {} 应为重写值 0.5, got {}",
                r.step,
                r.value
            );
            assert!(
                r.wall_time >= 2000.0,
                "step {} wall_time 应为新写入值",
                r.step
            );
        }
    }

    // 截断 + 边界 step 重写:keep=1 删 step>1,重写边界 step 1 → 无重复
    store.truncate_after_step("up1", 1).await.expect("truncate");
    store
        .insert_metrics(&[mk(1, 0.9, 3000.0)])
        .await
        .expect("boundary rewrite");
    let got2 = store
        .query_metrics(&MetricQuery {
            run_id: Some("up1".into()),
            ..Default::default()
        })
        .await
        .expect("query2");
    assert_eq!(
        got2.len(),
        2,
        "截断+边界重写后应为 step 0,1 各一行, got {:?}",
        got2.iter().map(|r| r.step).collect::<Vec<_>>()
    );
    let s1 = got2.iter().find(|r| r.step == 1).expect("step1 row");
    assert!(
        (s1.value - 0.9).abs() < 1e-9,
        "边界 step 1 应被重写覆盖, got {}",
        s1.value
    );

    // get_max_step:有数据但 MAX(step)=0 → Some(0)(不得误判为不存在)
    let run2 = RunMeta {
        run_id: "up2".into(),
        project: "up".into(),
        group_name: None,
        name: None,
        state: "running".into(),
        config: serde_json::json!({}),
        env: serde_json::json!({}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: None,
    };
    store.upsert_run(&run2).await.expect("upsert run2");
    store
        .insert_metrics(&[MetricRow {
            run_id: "up2".into(),
            step: 0,
            wall_time: 1000.0,
            key: "loss".into(),
            context: "train".into(),
            value: 1.0,
        }])
        .await
        .expect("insert up2");
    assert_eq!(
        store.get_max_step("up2").await.expect("max up2"),
        Some(0),
        "只有 step 0 的 run 应返回 Some(0) 而非 None"
    );
}

#[tokio::test]
async fn sqlite_metrics_upsert_same_step_last_write_wins() {
    let store = trailer_core::storage::new_sqlite_storage("sqlite::memory:")
        .await
        .expect("failed to open in-memory SQLite");
    contract_metrics_upsert(store).await;
}

#[tokio::test]
async fn file_metrics_upsert_same_step_last_write_wins() {
    let store = file_store("upsert").await;
    contract_metrics_upsert(store).await;
    cleanup("upsert");
}

#[cfg(feature = "pg")]
#[tokio::test]
async fn pg_metrics_upsert_same_step_last_write_wins() {
    let url = std::env::var("TRAILER_PG_URL")
        .unwrap_or_else(|_| "postgres://trailer:trailer@127.0.0.1:5432/trailer_test".into());
    let store = trailer_core::storage::new_pg_storage(&url)
        .await
        .expect("failed to open PG");
    contract_metrics_upsert(store).await;
}

/// PG 的 truncate_after_step 契约(resume/动态截断的存储根基)。
/// 之前只有 sqlite/file 入口——PG 实现零测试覆盖。两个 helper 合并进单个测试:
/// 共享同一 PG 库的测试并行跑时 rt1/rt2 会互相干扰,也少一次 DROP/CREATE 循环
/// (pg_type_typname_nsp_index 抖动随 PG 入口数量放大)。不做 DROP:迁移幂等。
#[cfg(feature = "pg")]
#[tokio::test]
async fn pg_truncate_after_step_contract() {
    let url = std::env::var("TRAILER_PG_URL")
        .unwrap_or_else(|_| "postgres://trailer:trailer@127.0.0.1:5432/trailer_test".into());
    let store = trailer_core::storage::new_pg_storage(&url)
        .await
        .expect("failed to open PG");
    // 自清理:共享 PG 库上重跑时 rt1/rt2 残留行会叠加(histograms insert 非幂等)
    for id in ["rt1", "rt2"] {
        let _ = store.delete_run(id).await;
    }
    contract_truncate_after_step(store.clone()).await;
    contract_truncate_clears_summary_when_empty(store).await;
}

// ─── Board 网络优化三后端契约(overview / batch states / 过滤与增量查询 / system/* 增量) ───
async fn contract_board_network_optimizations(store: Arc<dyn Storage>) {
    let mk_run = |id: &str, state: &str| RunMeta {
        run_id: id.into(),
        project: "net_opt".into(),
        group_name: None,
        name: Some(format!("run-{id}")),
        state: state.into(),
        config: serde_json::json!({"lr": 0.01}),
        env: serde_json::json!({"gpu": "H100"}),
        git_commit: None,
        sweep_id: None,
        created_at: 1000.0,
        heartbeat_at: None,
        tags: None,
        owner_id: Some(1),
    };
    store.upsert_run(&mk_run("no1", "running")).await.unwrap();
    store.upsert_run(&mk_run("no2", "finished")).await.unwrap();

    // 1) 空 run 的 tab counts 全 false
    let empty_counts = store.get_run_tab_counts("no1").await.unwrap();
    assert!(!empty_counts.metrics);
    assert!(!empty_counts.histograms);
    assert!(!empty_counts.texts);
    assert!(!empty_counts.tables);
    assert!(!empty_counts.media);
    assert!(empty_counts.figure_kinds.is_empty());
    assert_eq!(empty_counts.dashboards, 0);

    // 2) get_runs_states 批量查询
    let states = store
        .get_runs_states(&["no1".into(), "no2".into(), "missing".into()])
        .await
        .unwrap();
    assert_eq!(states.get("no1").map(String::as_str), Some("running"));
    assert_eq!(states.get("no2").map(String::as_str), Some("finished"));
    assert!(!states.contains_key("missing"));

    // 3) 写入各类数据(含多步与多 figure kind)
    store
        .insert_metrics(&[
            MetricRow {
                run_id: "no1".into(),
                step: 10,
                wall_time: 1001.0,
                key: "loss".into(),
                context: "train".into(),
                value: 1.0,
            },
            MetricRow {
                run_id: "no1".into(),
                step: 20,
                wall_time: 1002.0,
                key: "loss".into(),
                context: "train".into(),
                value: 0.5,
            },
            // system/* 指标:context 以 system/ 开头,独立 hw_step=5
            MetricRow {
                run_id: "no1".into(),
                step: 5,
                wall_time: 1002.0,
                key: "gpu_util".into(),
                context: "system/nvidia/gpu0".into(),
                value: 88.0,
            },
        ])
        .await
        .unwrap();

    store
        .insert_histograms(&[
            HistogramRow {
                run_id: "no1".into(),
                step: 10,
                wall_time: 1001.0,
                key: "w".into(),
                context: "l1".into(),
                bucket_limits: vec![0.0, 1.0],
                bucket_counts: vec![5, 10],
                min: 0.0,
                max: 1.0,
                num: 15,
                sum: 7.5,
                sum_squares: 4.0,
            },
            HistogramRow {
                run_id: "no1".into(),
                step: 20,
                wall_time: 1002.0,
                key: "w".into(),
                context: "l1".into(),
                bucket_limits: vec![0.0, 1.0],
                bucket_counts: vec![3, 12],
                min: 0.0,
                max: 1.0,
                num: 15,
                sum: 8.0,
                sum_squares: 5.0,
            },
        ])
        .await
        .unwrap();

    store
        .insert_texts(&[
            TextRow {
                run_id: "no1".into(),
                step: 1,
                name: "log_a".into(),
                body: "a1".into(),
            },
            TextRow {
                run_id: "no1".into(),
                step: 2,
                name: "log_b".into(),
                body: "b2".into(),
            },
            TextRow {
                run_id: "no1".into(),
                step: 3,
                name: "log_a".into(),
                body: "a3".into(),
            },
        ])
        .await
        .unwrap();

    for (name, kind, step) in [
        ("img", "png", 10),
        ("img", "png", 20),
        ("emb", "pca", 10),
        ("emb", "pca", 30),
        ("arch", "model", 0),
    ] {
        store
            .insert_figure(&FigureRow {
                run_id: "no1".into(),
                step,
                name: name.into(),
                kind: kind.into(),
                body: format!("{kind}-{step}"),
            })
            .await
            .unwrap();
    }

    store
        .insert_table(&TableRow {
            id: None,
            run_id: "no1".into(),
            step: 10,
            name: "eval".into(),
            columns: vec!["c1".into(), "c2".into()],
            data: serde_json::json!([[1, 2], [3, 4]]),
            row_count: 2,
            created_at: 1001.0,
        })
        .await
        .unwrap();
    store
        .insert_table(&TableRow {
            id: None,
            run_id: "no1".into(),
            step: 20,
            name: "eval".into(),
            columns: vec!["c1".into(), "c2".into()],
            data: serde_json::json!([[5, 6]]),
            row_count: 1,
            created_at: 1002.0,
        })
        .await
        .unwrap();

    store
        .insert_media(&MediaRow {
            id: None,
            run_id: "no1".into(),
            step: 10,
            name: "sample".into(),
            kind: "image".into(),
            ext: "png".into(),
            hash: "h1".into(),
            file_path: "media/no1/sample_10.png".into(),
            size: 123,
            created_at: 1001.0,
        })
        .await
        .unwrap();
    store
        .insert_media(&MediaRow {
            id: None,
            run_id: "no1".into(),
            step: 20,
            name: "clip".into(),
            kind: "video".into(),
            ext: "mp4".into(),
            hash: "h2".into(),
            file_path: "media/no1/clip_20.mp4".into(),
            size: 456,
            created_at: 1002.0,
        })
        .await
        .unwrap();

    store
        .insert_run_dashboard(&RunDashboardRow {
            id: None,
            run_id: "no1".into(),
            title: "Main".into(),
            layout: r#"{"version":3,"widgets":[]}"#.into(),
            created_at: 1001.0,
            updated_at: 1001.0,
        })
        .await
        .unwrap();

    // 4) get_run_tab_counts 应准确反映全部类型及去重有序 figure_kinds
    let counts = store.get_run_tab_counts("no1").await.unwrap();
    assert!(counts.metrics);
    assert!(counts.histograms);
    assert!(counts.texts);
    assert!(counts.tables);
    assert!(counts.media);
    assert_eq!(counts.figure_kinds, vec!["model", "pca", "png"]);
    assert_eq!(counts.dashboards, 1);

    // 5) query_figures_filtered: kinds + after_step
    let pca_inc = store
        .query_figures_filtered("no1", None, Some(&["pca".into()]), Some(10))
        .await
        .unwrap();
    assert_eq!(pca_inc.len(), 1);
    assert_eq!(pca_inc[0].kind, "pca");
    assert_eq!(pca_inc[0].step, 30);

    // 6) query_histograms_filtered: after_step
    let hist_inc = store
        .query_histograms_filtered("no1", None, None, Some(10))
        .await
        .unwrap();
    assert_eq!(hist_inc.len(), 1);
    assert_eq!(hist_inc[0].step, 20);

    // 7) query_tables_filtered: include_data=false 不返回 data 矩阵,保留 columns/row_count
    let tbl_meta = store
        .query_tables_filtered("no1", None, false, Some(10))
        .await
        .unwrap();
    assert_eq!(tbl_meta.len(), 1);
    assert_eq!(tbl_meta[0].step, 20);
    assert_eq!(tbl_meta[0].row_count, 1);
    assert_eq!(tbl_meta[0].columns, vec!["c1", "c2"]);
    assert_eq!(tbl_meta[0].data, serde_json::json!([]));

    // 8) query_media_filtered: kind + after_step
    let med_inc = store
        .query_media_filtered("no1", None, Some(10))
        .await
        .unwrap();
    assert_eq!(med_inc.len(), 1);
    assert_eq!(med_inc[0].step, 20);
    assert_eq!(med_inc[0].kind, "video");

    // 9) query_texts_limited: 空 name 跨全部分组 + after_step + limit 下推
    let txt_all = store
        .query_texts_limited("no1", "", Some(1), Some(1))
        .await
        .unwrap();
    assert_eq!(txt_all.len(), 1);
    assert_eq!(txt_all[0].step, 2);

    // 10) query_metrics 增量:全 run 轮询(key=None)跳过已无新步的普通指标,保留 system/* 独立 hw_step
    let inc_all = store
        .query_metrics(&MetricQuery {
            run_id: Some("no1".into()),
            after_step: Some(20),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(inc_all.len(), 1);
    assert_eq!(inc_all[0].key, "gpu_util");
    assert_eq!(inc_all[0].context, "system/nvidia/gpu0");

    // 单 key 精确查询(batch-query 语义):system/* 也严格遵守 step > after_step
    let inc_sys_single = store
        .query_metrics(&MetricQuery {
            run_id: Some("no1".into()),
            key: Some("gpu_util".into()),
            context: Some("system/nvidia/gpu0".into()),
            after_step: Some(5),
            ..Default::default()
        })
        .await
        .unwrap();
    assert!(inc_sys_single.is_empty());
}

#[tokio::test]
async fn sqlite_board_network_optimizations() {
    let store = trailer_core::storage::new_sqlite_storage("sqlite::memory:")
        .await
        .expect("failed to open in-memory SQLite");
    contract_board_network_optimizations(store).await;
}

#[tokio::test]
async fn file_board_network_optimizations() {
    let store = file_store("net_opt").await;
    contract_board_network_optimizations(store).await;
    cleanup("net_opt");
}

#[cfg(feature = "pg")]
#[tokio::test]
async fn pg_board_network_optimizations() {
    let url = std::env::var("TRAILER_PG_URL")
        .unwrap_or_else(|_| "postgres://trailer:trailer@127.0.0.1:5432/trailer_test".into());
    let store = trailer_core::storage::new_pg_storage(&url)
        .await
        .expect("failed to open PG");
    for id in ["no1", "no2"] {
        let _ = store.delete_run(id).await;
    }
    contract_board_network_optimizations(store).await;
}
