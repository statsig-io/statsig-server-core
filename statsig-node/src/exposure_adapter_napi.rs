use async_trait::async_trait;
use napi::{bindgen_prelude::Promise, threadsafe_function::ThreadsafeFunction};
use napi_derive::napi;
use serde_json::Value;
use statsig_rust::exposure_delivery::ExposureAdapter;

/// POC responsibility transfer: only the structured {accepted:true} result succeeds.
#[napi(object, object_to_js = false)]
pub struct ExposureAdapterNapi {
    #[napi(
        js_name = "send",
        ts_type = "(records: ExposureRecord[]) => Promise<{ accepted: boolean }>"
    )]
    pub send_fn: ThreadsafeFunction<Vec<Value>, Promise<Value>, Vec<Value>, false, true>,
}

#[async_trait]
impl ExposureAdapter for ExposureAdapterNapi {
    async fn send(&self, records: Vec<Value>) -> bool {
        // NAPI queues the call onto the owning JS thread. Value conversion creates a
        // fresh object graph on every attempt, protecting retained retry snapshots.
        let result = match self.send_fn.call_async(records).await {
            Ok(promise) => promise.await,
            Err(_) => return false,
        };
        matches!(result, Ok(Value::Object(ref value)) if value.len() == 1 && value.get("accepted") == Some(&Value::Bool(true)))
    }
}
