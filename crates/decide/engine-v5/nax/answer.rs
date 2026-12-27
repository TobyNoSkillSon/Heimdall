/// One request (the app's JSON: state and questions), `stop` checked before each forward.
pub fn answer(
    m: &MmBertNax,
    request: &Value,
    stop: &dyn Fn() -> Option<&'static str>,
) -> Result<Value> {
    let state = adapt(&match &request["state"] {
        Value::String(s) => s.clone(),
        Value::Null => bail!("missing state"),
        v => serde_json::to_string_pretty(v)?,
    });
    let questions = request
        .get("questions")
        .and_then(Value::as_object)
        .context("\"questions\" must be an object")?;
    let mut answers = Map::new();
    let mut longest = 0usize;
    let mut heads = Map::new();
    for (key, q) in questions {
        if let Some(reason) = stop() {
            bail!("{reason}");
        }
        let kind = kind(q, &m.classes).map_err(|err| anyhow!("{key}: {err}"))?;
        let text = match kind {
            Kind::Command(mark) => format!("{mark}\n{state}"),
            _ => state.clone(),
        };
        let h = m.heads(&text)?;
        if let Some(reason) = stop() {
            bail!("{reason}")
        }
        longest = longest.max(h.tokens);
        let a = match kind {
            Kind::Dispatch => dispatch_answer(q, &h, &m.classes)?,
            Kind::Suggest => head_answer(q, &h.probs["suggest"], &m.classes["suggest"])?,
            Kind::Command(_) => head_answer(q, &h.probs["command"], &m.classes["command"])?,
        };
        let shown: &[&str] = match kind {
            Kind::Dispatch => &["decision", "ack"],
            Kind::Suggest => &["suggest"],
            Kind::Command(_) => &["command"],
        };
        for name in shown {
            let row: Map<String, Value> = m.classes[*name]
                .iter()
                .zip(&h.probs[*name])
                .map(|(c, p)| (c.clone(), json!(p)))
                .collect();
            heads.insert(name.to_string(), Value::Object(row));
        }
        answers.insert(key.clone(), a);
    }
    Ok(
        json!({"usage": {"input_tokens": longest, "output_tokens": 0}, "answers": Value::Object(answers),
              "heads": Value::Object(heads), "backend": m.backend_name(),
              "precision": m.precision_name()}),
    )
}
