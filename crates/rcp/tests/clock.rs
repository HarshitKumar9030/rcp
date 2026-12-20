mod common;
use common::H;
use serde_json::json;

#[test]
fn five_minute_clock_survives_restart_and_coalesces_missed_ticks() {
    let mut h = H::new();
    let ws = h.ws("project");
    let pid = h.bind(&ws);
    let other = h.bind(&h.ws("other"));
    h.set_time("2026-01-01T12:00:00Z");
    let mut c = h.bridge();
    assert_eq!(
        c.call("clock/now", json!({})).unwrap()["now"],
        "2026-01-01T12:00:00.000Z"
    );
    for seconds in [0, -1, 31536001] {
        assert!(c
            .call(
                "clock/every",
                json!({"project_id":pid,"every_seconds":seconds,"task":"test"})
            )
            .is_err());
    }
    let timer = c
        .call(
            "clock/every",
            json!({"project_id":pid,"every_seconds":300,"task":"Check job progress"}),
        )
        .unwrap();
    let args = json!({"project_id":pid});
    h.restart();
    let mut c = h.bridge();
    h.set_time("2026-01-01T12:04:59Z");
    assert_eq!(c.call("clock/take", args.clone()).unwrap()["wait_ms"], 1000);
    h.set_time("2026-01-01T12:05:00Z");
    assert_eq!(
        c.call("clock/cancel", json!({"project_id":other,"id":timer["id"]}))
            .unwrap()["cancelled"],
        false
    );
    assert!(h
        .session_start("s", &ws, "startup")
        .unwrap()
        .contains("Check job progress"));
    assert_eq!(
        c.call("clock/take", args.clone()).unwrap()["tasks"],
        json!([])
    );
    h.set_time("2026-01-01T12:21:00Z");
    assert!(h
        .prompt("s", &ws, "hello")
        .unwrap()
        .contains("Check job progress"));
    let list = c.call("clock/list", args.clone()).unwrap();
    assert_eq!(list["tasks"][0]["due_at"], "2026-01-01T12:25:00.000Z");
    assert_eq!(
        c.call("clock/cancel", json!({"project_id":pid,"id":timer["id"]}))
            .unwrap()["cancelled"],
        true
    );
    assert_eq!(c.call("clock/list", args).unwrap()["tasks"], json!([]));
}
