use super::*;
use local::{FileSpec, Package};
pub(in crate::library) const PACKAGE: &Package = &Package {
    id: ID,
    folder: "mel-roformer-mlx",
    label: "Mel-Band RoFormer · Rust (local)",
    base: concat!(
        "https://huggingface.co/mlx-community/mel-roformer-mlx/resolve/",
        "639de4848eb79a9e29cc8cba3c01170ddf165eef"
    ),
    files: &[FileSpec {
        name: "model.safetensors",
        size: 912885288,
        sha: "86eee1472d825bf978bc6b6bb104bb71cb7950c4fea9dd192a8c55ed2db28b27",
    }],
};
pub(super) fn load(path: &FsPath) -> Result<model::Model, Error> {
    model::Model::load(&PACKAGE.files[0].read(path)?).map_err(inference_error)
}
pub(in crate::library) async fn family(s: &AppState) -> Value {
    let pkg = PACKAGE.info(s).await;
    json!({"id":ID,"family":"mel_band_roformer","displayName":"Mel-Band RoFormer · Rust",
        "summary":"Split a mono or stereo WAV into vocals and instrumental locally. Install downloads weights from Hugging Face. CPU processing can be slow.",
        "tasks":["sep"],"languages":[],"packages":[pkg]})
}
