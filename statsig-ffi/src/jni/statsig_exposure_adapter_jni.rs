use async_trait::async_trait;
use jni::objects::{GlobalRef, JObject, JValue};
use jni::{errors::Result, JNIEnv, JavaVM};
use serde_json::Value;
use statsig_rust::exposure_delivery::ExposureAdapter;
use std::sync::Arc;

pub(super) struct JavaExposureAdapter {
    vm: Arc<JavaVM>,
    callback: GlobalRef,
}

impl JavaExposureAdapter {
    pub(super) fn new(env: &JNIEnv, adapter: JObject) -> Result<Self> {
        Ok(Self {
            vm: Arc::new(env.get_java_vm()?),
            callback: env.new_global_ref(adapter)?,
        })
    }
}

#[async_trait]
impl ExposureAdapter for JavaExposureAdapter {
    async fn send(&self, records: Vec<Value>) -> bool {
        let vm = self.vm.clone();
        let callback = self.callback.clone();
        // Customer I/O must not occupy a Core async runtime worker.
        tokio::task::spawn_blocking(move || -> Result<bool> {
            let mut env = vm.attach_current_thread_as_daemon()?;
            let result = env.with_local_frame(4, |env| {
                let batch = env.new_string(Value::Array(records).to_string())?;
                env.call_method(
                    &callback,
                    "send",
                    "(Ljava/lang/String;)Z",
                    &[JValue::Object(&batch)],
                )?
                .z()
            });
            // Translate a Java exception to a failed attempt before reusing the JNI thread.
            if env.exception_check()? {
                env.exception_clear()?;
                return Ok(false);
            }
            result
        })
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false)
    }
}
