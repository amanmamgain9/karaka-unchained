//! The plugin provides the engine as the `dyn CompactionEngine` port, over
//! the ports it reads.

use karaka_compaction::{CompactionEngine, CompactionHooksPlugin};
use karaka_compaction_basic::{CompactionBasicPlugin, resolve_config};
use karaka_kernel::Runtime;
use karaka_model::ModelsPlugin;
use karaka_session::SessionsPlugin;
use karaka_session_projection::SessionProjectionsPlugin;
use karaka_token_meter::TokenMeterPlugin;
use serde_json::json;

#[tokio::test]
async fn the_plugin_provides_the_engine_port() {
    let config =
        resolve_config(&json!({ "auto": false, "thresholdRatio": 0.5, "retainTokens": 10 }))
            .unwrap();
    let runtime = Runtime::start(vec![
        Box::new(CompactionBasicPlugin::new(config)),
        Box::new(SessionsPlugin),
        Box::new(SessionProjectionsPlugin),
        Box::new(TokenMeterPlugin),
        Box::new(ModelsPlugin),
        Box::new(CompactionHooksPlugin),
    ])
    .await
    .expect("the runtime starts");
    // The port is there to get.
    let _engine = runtime.get::<dyn CompactionEngine>();
    assert!(runtime.plugins().contains(&"compaction-basic"));
}
