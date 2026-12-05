use axum::http::StatusCode;
use serde_json::json;

use crate::support::{TestApp, admin, client, expired, forged, token, warehouse};

#[tokio::test]
async fn tokens_are_verified_with_the_backend_keys() {
    let t = TestApp::start().await;
    for bad in [
        None,
        Some(String::new()),
        Some("garbage".into()),
        Some(forged("admin")),
        Some(expired("client")),
    ] {
        let answer = t.get("/api/v1/deliveries", bad.as_deref()).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{bad:?}");
        assert!(answer.body["message"].is_string());
    }
    assert_eq!(
        t.get("/api/v1/deliveries", Some(&client("client")))
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn a_backend_outage_before_the_keys_are_known_is_503() {
    let t = TestApp::start().await;
    t.backend.set_jwks_down(true);
    let answer = t.get("/api/v1/deliveries", Some(&client("client"))).await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(answer.body["message"], "Backend unavailable");
}

#[tokio::test]
async fn customers_see_their_own_deliveries_and_staff_see_all() {
    let t = TestApp::start().await;
    t.backend.city(1, "Gdańsk");
    let mine = t.shipped(1, "client").await;
    t.shop("order.paid", 2, "other").await;

    let answer = t
        .get("/api/v1/orders/1/delivery", Some(&client("client")))
        .await;
    assert_eq!(answer.status, StatusCode::OK);
    let body = &answer.body;
    assert_eq!(body["id"], mine);
    assert_eq!(body["orderId"], 1);
    assert_eq!(body["username"], "client");
    assert_eq!(body["status"], "PACKED");
    assert_eq!(body["destination"]["city"], "Gdańsk");
    assert!(body["trackingCode"].as_str().unwrap().starts_with("AWX"));
    assert!(body["estimatedDelivery"].is_string());
    assert_eq!(body["events"].as_array().unwrap().len(), 2);
    assert_eq!(body["events"][1]["actor"], "shop");

    // Another customer's delivery is not found, so its existence is not revealed.
    assert_eq!(
        t.get("/api/v1/orders/1/delivery", Some(&client("other")))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        t.get(
            &format!("/api/v1/deliveries/{mine}"),
            Some(&client("other"))
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        t.get("/api/v1/orders/1/delivery", Some(&warehouse()))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        t.get("/api/v1/orders/3/delivery", Some(&admin()))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        t.get("/api/v1/orders/x/delivery", Some(&admin()))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );

    let own = t
        .get("/api/v1/deliveries", Some(&client("client")))
        .await
        .body;
    assert_eq!(own["totalElements"], 1);
    let all = t.get("/api/v1/deliveries", Some(&admin())).await.body;
    assert_eq!(all["totalElements"], 2);
    let booked = t
        .get(
            "/api/v1/deliveries?status=booked&username=other",
            Some(&warehouse()),
        )
        .await
        .body;
    assert_eq!(booked["totalElements"], 1);
    assert_eq!(
        t.get("/api/v1/deliveries?username=other", Some(&client("client")))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        t.get("/api/v1/deliveries?status=LOST", Some(&admin()))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        t.get("/api/v1/deliveries?size=0", Some(&admin()))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    let paged = t
        .get("/api/v1/deliveries?size=1&page=1", Some(&admin()))
        .await
        .body;
    assert_eq!(
        (
            paged["content"].as_array().unwrap().len(),
            paged["totalPages"].as_i64()
        ),
        (1, Some(2))
    );
}

#[tokio::test]
async fn public_tracking_hides_the_order_and_the_customer() {
    let t = TestApp::start().await;
    t.backend.city(1, "Gdańsk");
    t.shipped(1, "client").await;
    let code = t
        .get("/api/v1/orders/1/delivery", Some(&client("client")))
        .await
        .body["trackingCode"]
        .as_str()
        .unwrap()
        .to_owned();
    let answer = t
        .get(
            &format!("/api/v1/deliveries/track/{}", code.to_lowercase()),
            None,
        )
        .await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.body["status"], "PACKED");
    for hidden in ["orderId", "username", "destination"] {
        assert!(answer.body.get(hidden).is_none(), "{hidden}");
    }
    assert_eq!(
        t.get("/api/v1/deliveries/track/AWX0000000000", None)
            .await
            .status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
#[expect(clippy::too_many_lines, reason = "one scenario, step by step")]
async fn testers_script_and_advance_their_own_delivery() {
    let t = TestApp::start().await;
    let id = t.shipped(1, "client").await;
    let me = client("client");
    let script = |attempts: serde_json::Value| Some(json!({ "attempts": attempts }));
    let path = |action: &str| format!("/api/v1/deliveries/{id}/courier/{action}");

    assert_eq!(
        t.call("PUT", &path("script"), Some(&me), script(json!([])))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        t.call(
            "PUT",
            &path("script"),
            Some(&me),
            script(json!(["FAIL", "FAIL", "FAIL"]))
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        t.call("PUT", &path("script"), Some(&me), script(json!(["MAYBE"])))
            .await
            .status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        t.call("PUT", &path("script"), Some(&me), None).await.status,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        t.call(
            "PUT",
            &path("script"),
            Some(&client("other")),
            script(json!(["FAIL"]))
        )
        .await
        .status,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        t.call(
            "PUT",
            &path("script"),
            Some(&warehouse()),
            script(json!(["FAIL"]))
        )
        .await
        .status,
        StatusCode::FORBIDDEN
    );
    let scripted = t
        .call(
            "PUT",
            &path("script"),
            Some(&me),
            script(json!(["fail", "DELIVER"])),
        )
        .await;
    assert_eq!(scripted.status, StatusCode::OK);
    assert_eq!(scripted.body["scripted"], json!(["FAIL", "DELIVER"]));

    let mut statuses = Vec::new();
    for _ in 0..5 {
        let answer = t
            .call("POST", &path("advance"), Some(&warehouse()), None)
            .await;
        assert_eq!(answer.status, StatusCode::OK);
        statuses.push(answer.body["status"].as_str().unwrap().to_owned());
    }
    assert_eq!(
        statuses,
        [
            "IN_TRANSIT",
            "OUT_FOR_DELIVERY",
            "FAILED_ATTEMPT",
            "OUT_FOR_DELIVERY",
            "DELIVERED"
        ]
    );
    let done = t.call("POST", &path("advance"), Some(&me), None).await;
    assert_eq!(
        (done.status, done.body["message"].as_str()),
        (StatusCode::CONFLICT, Some("Delivery is finished"))
    );
    assert_eq!(
        t.call(
            "PUT",
            &path("paused"),
            Some(&me),
            Some(json!({"paused": true}))
        )
        .await
        .status,
        StatusCode::CONFLICT
    );

    let timeline = t
        .get(&format!("/api/v1/deliveries/{id}"), Some(&me))
        .await
        .body;
    let actors: Vec<&str> = timeline["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["actor"].as_str().unwrap())
        .collect();
    assert_eq!(
        actors,
        [
            "shop", "shop", "tester", "tester", "tester", "tester", "tester"
        ]
    );
}

#[tokio::test]
async fn a_booked_delivery_cannot_be_advanced_and_pausing_freezes_the_estimate() {
    let t = TestApp::start().await;
    t.shop("order.paid", 1, "client").await;
    let id = t.delivery_id(1).await;
    let me = client("client");
    let answer = t
        .call(
            "POST",
            &format!("/api/v1/deliveries/{id}/courier/advance"),
            Some(&me),
            None,
        )
        .await;
    assert_eq!(answer.status, StatusCode::CONFLICT);

    t.shop("shipment.shipped", 1, "client").await;
    let paused = t
        .call(
            "PUT",
            &format!("/api/v1/deliveries/{id}/courier/paused"),
            Some(&me),
            Some(json!({"paused": true})),
        )
        .await;
    assert_eq!(paused.body["paused"], true);
    assert!(paused.body["estimatedDelivery"].is_null());
    assert!(paused.body["nextStepAt"].is_null());
    let resumed = t
        .call(
            "PUT",
            &format!("/api/v1/deliveries/{id}/courier/paused"),
            Some(&admin()),
            Some(json!({"paused": false})),
        )
        .await;
    assert_eq!(resumed.body["paused"], false);
    assert!(resumed.body["estimatedDelivery"].is_string());
    assert_eq!(
        t.call(
            "PUT",
            &format!("/api/v1/deliveries/{id}/courier/paused"),
            Some(&me),
            Some(json!({}))
        )
        .await
        .status,
        StatusCode::BAD_REQUEST
    );
}

#[tokio::test]
async fn courier_settings_are_for_admins() {
    let t = TestApp::start().await;
    assert_eq!(
        t.get("/api/v1/admin/deliveries/courier", Some(&client("client")))
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    let settings = t
        .get("/api/v1/admin/deliveries/courier", Some(&admin()))
        .await
        .body;
    assert_eq!(settings["maxAttempts"], 2);
    assert_eq!(settings["stepIntervalSeconds"], 60.0);
    let _ = token;
}

#[tokio::test]
async fn health_openapi_and_unknown_paths() {
    let t = TestApp::start().await;
    let health = t.get("/actuator/health", None).await;
    assert_eq!(health.status, StatusCode::OK);
    assert_eq!(health.body["status"], "UP");
    assert!(health.body["components"].get("broker").is_none());
    let docs = t.get("/v3/api-docs", None).await;
    assert_eq!(docs.status, StatusCode::OK);
    assert_eq!(docs.body["info"]["title"], "Delivery service");
    let missing = t.get("/api/v1/nothing", None).await;
    assert_eq!(missing.status, StatusCode::NOT_FOUND);
    assert_eq!(
        t.get("/mfe/delivery/nope.js", None).await.status,
        StatusCode::NOT_FOUND
    );
    assert!(missing.headers.contains_key("x-request-id"));
}

#[tokio::test]
async fn the_micro_frontend_is_served_when_built() {
    let built = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("mfe/dist/remote.js");
    if !built.exists() {
        return;
    }
    let t = TestApp::start().await;
    let answer = t.get("/mfe/delivery/remote.js", None).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.headers["cache-control"], "no-cache");
    assert!(
        answer.headers["content-type"]
            .to_str()
            .unwrap()
            .contains("javascript")
    );
}

#[tokio::test]
async fn the_openapi_document_names_every_route() {
    let t = TestApp::start().await;
    let docs = t.call("GET", "/v3/api-docs", None, None).await.body;
    for path in [
        "/api/v1/deliveries",
        "/api/v1/deliveries/{id}",
        "/api/v1/orders/{orderId}/delivery",
        "/api/v1/deliveries/track/{trackingCode}",
        "/api/v1/deliveries/{id}/courier/advance",
        "/api/v1/deliveries/{id}/courier/script",
        "/api/v1/deliveries/{id}/courier/paused",
        "/api/v1/admin/deliveries/courier",
    ] {
        assert!(docs["paths"].get(path).is_some(), "{path}");
    }
}
