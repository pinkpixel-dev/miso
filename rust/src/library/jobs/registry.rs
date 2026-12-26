use super::*;
use serde::Deserialize;
use std::sync::LazyLock;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Task {
    pub id: String,
    pub label: String,
    pub package_ids: Vec<String>,
    pub input_roles: Vec<String>,
    #[serde(default)]
    pub optional_input_roles: Vec<String>,
    fields: Vec<Value>,
}

static TASKS: LazyLock<Vec<Task>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../registry/tasks.json"))
        .expect("embedded task definitions")
});
pub(super) static PACKAGES: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../registry/packages.json"))
        .expect("embedded package definitions")
});

// Reuse the studio's remix tools while keeping remote controls unchanged.
pub(in crate::library) fn remix_fields(base: &Value) -> Vec<Value> {
    let mut fields: Vec<Value> = base["fields"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["name"] != "steps" && v["name"] != "seed")
        .cloned()
        .collect();
    let spec: Value = serde_json::from_str(ace::SPEC).expect("ACE-Step definition");
    fields.extend(
        spec["fields"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|v| {
                matches!(
                    v["name"].as_str(),
                    Some(
                        "language"
                            | "lyricFocus"
                            | "seed"
                            | "lyricGuide"
                            | "lyricTiming"
                            | "vocalStyle"
                            | "deEss"
                            | "vocalPresence"
                    )
                )
            })
            .cloned(),
    );
    fields
}
pub(in crate::library) fn repair_spec() -> Value {
    let mut spec: Value = serde_json::from_str(ace::SPEC).expect("ACE-Step definition");
    spec["id"] = json!(ace::REPAIR);
    spec["label"] = json!("Repair English lyrics");
    spec["shortLabel"] = json!("Lyric repairs");
    spec["summary"]=json!("Check the full song, recover skipped lines and repair up to three sections. Saves a separate take.");
    spec["inputRoles"] = json!(["source", "alternate"]);
    spec["optionalInputRoles"] = json!(["alternate"]);
    spec["inputRoleLabels"] = json!({"alternate":{
        "label":"Alternate take (optional)",
        "help":"Choose a WAV of the same song to recover missing lines before repainting. Matching sections include the backing music. Quick repair skips new generation."
    }});
    spec["vocals"] = json!("required");
    spec.as_object_mut().unwrap().remove("guidedPrompt");
    let fields = spec["fields"].as_array_mut().unwrap();
    fields.retain(|v| {
        !matches!(
            v["name"].as_str(),
            Some("lyricCheck" | "durationSeconds" | "lyricTiming" | "lyricGuide" | "language")
        )
    });
    fields.insert(2,json!({
        "name":"repairScope","label":"Repair scope","kind":"choice","required":false,"default":"whole",
        "values":[{"value":"whole","label":"Whole song"},{"value":"final","label":"Final chorus only"},{"value":"repeats","label":"Extra repeats only"},{"value":"missing","label":"Missing words only"},{"value":"quick","label":"Quick repair"},{"value":"verse","label":"Recover verse lines"}],
        "help":"Quick repair skips generation. Recover verse lines can generate short, independent takes for entirely missing lines outside a chorus. Voice and backing may change. Use [Chorus] or [Final Chorus] for the last chorus."
    }));
    for f in fields {
        if f["name"] == "prompt" {
            f["required"] = json!(false);
        }
        if f["name"] == "lyrics" {
            f["required"] = json!(true);
            f["help"]=json!("Enter the complete English lyrics, including each chorus. Use [Repeat Chorus] for identical repeats.");
        }
    }
    spec
}
pub(super) fn task(id: &str, model: &str) -> Result<&'static Task, Error> {
    if model == ace::ID && matches!(id, ace::COVER | ace::REPAINT) {
        static REMIX: LazyLock<Vec<Task>> = LazyLock::new(|| {
            let tasks: Vec<Value> =
                serde_json::from_str(include_str!("../../../registry/tasks.json"))
                    .expect("embedded tasks");
            tasks
                .into_iter()
                .filter(|t| t["id"] == ace::COVER || t["id"] == ace::REPAINT)
                .map(|mut t| {
                    t["fields"] = json!(remix_fields(&t));
                    t["packageIds"] = json!([ace::ID]);
                    serde_json::from_value(t).expect("ACE-Step remix definition")
                })
                .collect()
        });
        return REMIX.iter().find(|t| t.id == id).ok_or_else(missing);
    }
    if id == ace::REPAIR && model == ace::ID {
        static REPAIR: LazyLock<Task> = LazyLock::new(|| {
            serde_json::from_value(repair_spec()).expect("ACE-Step repair definition")
        });
        return Ok(&REPAIR);
    }
    if id == ace::TASK && model == ace::ID {
        static LOCAL: LazyLock<Task> =
            LazyLock::new(|| serde_json::from_str(ace::SPEC).expect("ACE-Step definition"));
        return Ok(&LOCAL);
    }
    if id == musicgen::TASK && model == musicgen::ID {
        static LOCAL: LazyLock<Task> =
            LazyLock::new(|| serde_json::from_str(musicgen::SPEC).expect("MusicGen definition"));
        return Ok(&LOCAL);
    }
    let t = TASKS
        .iter()
        .find(|t| t.id == id)
        .ok_or_else(|| bad("Unknown task"))?;
    if (model == LOCAL_MIDI && id == "analyze.midi")
        || (model == roformer::ID && id == "stems.separate")
    {
        return Ok(t);
    }
    if !t.package_ids.iter().any(|s| s == model) || PACKAGES.get(model).is_none() {
        return Err(bad("That model package cannot run this task"));
    }
    Ok(t)
}

impl Task {
    pub fn validate(&self, raw: &Value) -> Result<Value, Error> {
        if !raw.is_object() && !raw.is_null() {
            return Err(bad("Parameters must be an object"));
        }
        let mut out = json!({});
        for field in &self.fields {
            let key = field["name"].as_str().unwrap();
            let given = &raw[key];
            if given.is_null() || given == "" {
                if field["required"] == true {
                    return Err(bad(&format!("{key} is required")));
                }
                if let Some(v) = field.get("default") {
                    out[key] = v.clone()
                }
                continue;
            }
            if field["kind"] == "number" {
                let number = given
                    .as_f64()
                    .or_else(|| given.as_str()?.trim().parse().ok())
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| bad(&format!("{key} must be a number")))?;
                if field["min"].as_f64().is_some_and(|v| number < v)
                    || field["max"].as_f64().is_some_and(|v| number > v)
                {
                    return Err(bad(&format!("{key} is outside the supported range")));
                }
                out[key] = if number.fract() == 0. && number.abs() < 9_007_199_254_740_992. {
                    json!(number as i64)
                } else {
                    json!(number)
                };
            } else {
                if !given.is_string() {
                    return Err(bad(&format!("{key} must be text")));
                }
                if field["values"]
                    .as_array()
                    .is_some_and(|choices| !choices.iter().any(|v| v["value"] == *given))
                {
                    return Err(bad(&format!("Invalid choice for {key}")));
                }
                out[key] = given.clone();
            }
        }
        if self.id == "remix.repaint" && out["regionStart"].as_f64() >= out["regionEnd"].as_f64() {
            return Err(bad("The region has to end after it starts"));
        }
        if out["cot"] == "off" && out["abc"].as_str().is_some_and(|s| !s.trim().is_empty()) {
            return Err(bad("Enable score planning or clear the score"));
        }
        if self.package_ids.iter().any(|pkg| pkg == ace::ID) {
            if !raw["steps"].is_null() && raw["steps"] != 8 && raw["steps"] != "8" {
                return Err(bad(
                    "Local ACE-Step uses the fixed eight-step Turbo schedule",
                ));
            }
            ace::validate(&self.id, &mut out)?;
        }
        if self.id == musicgen::TASK {
            musicgen::validate(&mut out)?;
        }
        Ok(out)
    }

    pub fn server_task(&self, staged: &Value) -> &'static str {
        match self.id.as_str() {
            "analyze.midi" => "midi",
            "stems.separate" => "sep",
            "voice.rvc" => "vc",
            "generate.sing" if staged["prosodyRef"].is_null() => "tts",
            "voice.vevo2" | "generate.sing" => "svc",
            _ => "gen",
        }
    }

    // Only validated fields reach the wire. The backend uses nested options
    // for YuE2 and RVC and top-level fields for the other model families.
    pub fn request(&self, params: &Value, staged: &Value) -> Value {
        let mut body = json!({});
        let id = self.id.as_str();
        for (role, key) in [
            ("source", "audio"),
            ("voiceRef", "voice_ref"),
            ("prosodyRef", "prosody_ref"),
        ] {
            if let Some(v) = staged.get(role) {
                body[key] = v.clone()
            }
        }
        let route = match id {
            "generate.text2music" => "text2music",
            "remix.repaint" => "repaint",
            "remix.cover" => "cover",
            "remix.covernofsq" => "cover-nofsq",
            "voice.vevo2" => "style_preserved_svc",
            "generate.sing" if staged["prosodyRef"].is_null() => "text_to_singing",
            "generate.sing" => "humming_to_singing",
            _ => "",
        };
        if !route.is_empty() {
            body["task_route"] = json!(route)
        }
        if id.starts_with("remix.") {
            body["text"] = json!("")
        }
        if matches!(id, "generate.yue2" | "voice.rvc") {
            body["options"] = json!({})
        }
        for (name, v) in params.as_object().unwrap() {
            let key = match name.as_str() {
                "prompt" if id == "generate.yue2" => "style",
                "prompt" => "text",
                "lyrics" if id == "generate.sing" => "target_text",
                "durationSeconds" => "duration_seconds",
                "guidanceScale" => "guidance_scale",
                "arGuidanceScale" => "ar_guidance_scale",
                "topK" => "top_k",
                "steps" => "num_inference_steps",
                "negativePrompt" => "negative_prompt",
                "regionStart" => "repaint_start",
                "regionEnd" => "repaint_end",
                "strength" => "repaint_strength",
                "maxTokens" if id == "generate.yue2" => "semantic_max_tokens",
                "maxTokens" => "max_tokens",
                "voiceId" => "voice_id",
                "semitoneShift" if id == "voice.vevo2" => {
                    if v.as_f64() == Some(0.) {
                        continue;
                    }
                    "source_shift_steps"
                }
                "semitoneShift" => "semitone_shift",
                "retrievalBlend" => "retrieval_blend",
                "pitchFilterRadius" => "pitch_filter_radius",
                other => other,
            };
            if key == "abc" {
                if let Some(abc) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    body["options"]["abc"] = json!(abc)
                }
            } else if id == "voice.rvc"
                || (id == "generate.yue2" && !matches!(key, "lyrics" | "seed"))
            {
                body["options"][key] = v.clone();
            } else {
                body[key] = v.clone();
            }
        }
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn matches_typescript_builders() {
        let cases: Vec<Value> =
            serde_json::from_str(include_str!("../../../registry/cases.json")).unwrap();
        assert_eq!(cases.len(), TASKS.len() * 2);
        for case in cases {
            let task = TASKS.iter().find(|t| case["id"] == t.id).unwrap();
            for model in &task.package_ids {
                assert!(PACKAGES[model]["directory"].is_string())
            }
            let params = task.validate(&case["input"]).unwrap();
            assert_eq!(case["params"], params, "{}", task.id);
            assert_eq!(case["task"], task.server_task(&case["staged"]));
            assert_eq!(
                case["request"],
                task.request(&params, &case["staged"]),
                "{}",
                task.id
            );
        }
    }
}
