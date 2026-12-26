// HTTP compatibility adapter. Registry validation, scheduling, audio preparation
// and persistence are local. Only inference and management cross this boundary.
use super::*;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use reqwest::RequestBuilder;
use tokio_util::io::ReaderStream;

const FILENAME: &percent_encoding::AsciiSet = &NON_ALPHANUMERIC
    .remove(b'.')
    .remove(b'_')
    .remove(b'-')
    .remove(b'~');
pub(super) struct Backend {
    pub base: String,
    client: reqwest::Client,
}

impl Backend {
    pub async fn current(s: &AppState) -> Result<Self, Error> {
        let settings = crate::settings::get_settings(State(s.clone())).await?;
        Ok(Self {
            base: text(&settings.0, "backendUrl")?,
            client: s.client.clone(),
        })
    }
    pub fn at(s: &AppState, base: String) -> Self {
        Self {
            base,
            client: s.client.clone(),
        }
    }
    fn post(&self, path: &str) -> RequestBuilder {
        self.client.post(format!("{}{}", self.base, path))
    }
    async fn call(
        &self,
        request: RequestBuilder,
        timeout: u64,
        limit: usize,
    ) -> Result<Value, Error> {
        let mut response = request
            .timeout(Duration::from_secs(timeout))
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    failed("Model backend timed out")
                } else {
                    failed("Cannot reach the model backend")
                }
            })?;
        let status = response.status();
        if status == StatusCode::SERVICE_UNAVAILABLE {
            return Err(err(status, "The model backend is busy"));
        }
        if status == StatusCode::FORBIDDEN {
            return Err(err(status, "This server does not allow model management"));
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| failed("Backend response interrupted"))?
        {
            if bytes.len() + chunk.len() > limit {
                return Err(failed("Model response exceeds the size limit"));
            }
            bytes.extend_from_slice(&chunk);
        }
        let body = serde_json::from_slice::<Value>(&bytes);
        if !status.is_success() {
            let fallback = format!("Model backend returned HTTP {status}");
            let message = body
                .as_ref()
                .ok()
                .and_then(|b| b["error"]["message"].as_str())
                .unwrap_or(&fallback);
            return Err(failed(message));
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        body.map_err(|_| failed("Invalid JSON from model backend"))
    }
    pub async fn get(&self, path: &str) -> Result<Value, Error> {
        self.call(
            self.client.get(format!("{}{}", self.base, path)),
            15,
            8 << 20,
        )
        .await
    }
    pub async fn manage(&self, path: &str, body: Value) -> Result<Value, Error> {
        self.call(self.post(path).json(&body), 600, 8 << 20).await
    }
    async fn models(&self) -> Result<Vec<Value>, Error> {
        let mut response = self.get("/v1/models").await?;
        serde_json::from_value(response["data"].take()).map_err(|_| failed("Invalid model list"))
    }
    async fn free(&self, models: &[Value]) -> Result<(), Error> {
        for m in models.iter().filter(|m| m["loaded"] == true) {
            let id = text(m, "id")?;
            self.manage("/v1/models/unload", json!({"id":id})).await?;
        }
        Ok(())
    }
    pub async fn load(&self, model: &str, task: &str) -> Result<(), Error> {
        let id = format!("miso:{model}");
        let models = self.models().await?;
        if models
            .iter()
            .any(|m| m["loaded"] == true && m["task"] == task && m["id"] == id)
        {
            return Ok(());
        }
        let sizes = self.get("/v1/ui/models/package-sizes").await?;
        let pkg = &registry::PACKAGES[model];
        if sizes["state"] != "running" {
            let entries = sizes["data"]
                .as_array()
                .ok_or_else(|| failed("Invalid package report"))?;
            let installed = |name: &str| {
                entries
                    .iter()
                    .any(|p| p["id"] == name && p["installed"] == true)
            };
            if !installed(model) {
                return Err(failed(&format!("{model} is not installed on this backend")));
            }
            if model.starts_with("yue2_main_") && !installed("yue2_vae_f16") {
                return Err(failed("YuE2 also requires yue2_vae_f16"));
            }
        }
        let root = self.get("/v1/ui/models-root").await?;
        let base = root["models_root"]
            .as_str()
            .filter(|r| !r.is_empty())
            .ok_or_else(|| failed("Missing models root"))?;
        let path = format!("{}/{}", base.trim_end_matches('/'), text(pkg, "directory")?);
        let mut body =
            json!({"id":id,"path":path,"family":pkg["family"],"mode":"offline","task":task});
        if let Some(options) = pkg.get("sessionOptions") {
            body["session_options"] = options.clone()
        }
        self.free(&models).await?;
        self.manage("/v1/models/load", body).await?;
        Ok(())
    }
    pub async fn stage(&self, file: std::fs::File, name: &str) -> Result<String, Error> {
        let len = file.metadata().map_err(storage::io_error)?.len();
        let body = reqwest::Body::wrap_stream(ReaderStream::new(tokio::fs::File::from_std(file)));
        let request = self
            .post("/v1/ui/upload")
            .header("content-type", "application/octet-stream")
            .header("content-length", len)
            .header(
                "x-audiocpp-filename",
                utf8_percent_encode(media::basename(name), FILENAME).to_string(),
            )
            .body(body);
        let value = self.call(request, 1800, 1 << 20).await?;
        value["path"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| failed("Backend did not return a staged path"))
    }
    pub async fn infer(&self, model: &str, request: Value) -> Result<Value, Error> {
        let body = json!({"model":format!("miso:{model}"),"request":request});
        self.call(self.post("/v1/tasks/run").json(&body), 3600, 512 << 20)
            .await
    }
}

pub async fn unload(State(s): State<AppState>) -> ResultJson {
    let _lock = s
        .queue
        .gpu
        .try_lock()
        .map_err(|_| conflict("A job is using the backend"))?;
    let backend = Backend::current(&s).await?;
    backend.free(&backend.models().await?).await?;
    Ok(Json(json!({"unloaded":true})))
}
