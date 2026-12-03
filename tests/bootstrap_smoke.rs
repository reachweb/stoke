use laravel::Application;
use laravel::testing::MakesHttpRequests;

#[laravel::test]
async fn health_route_responds_ok(app: Application) {
    app.get("/up").await.assert_ok();
}

#[laravel::test]
async fn api_version_injects_app_state(app: Application) {
    app.get("/api/version")
        .await
        .assert_ok()
        .assert_json_path("brand", "Stoke");
}
