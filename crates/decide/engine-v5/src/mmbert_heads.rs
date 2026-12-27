fn argmax(p: &[HeadScore]) -> usize {
    p.iter().enumerate().fold(0, |b, (i, v)| if *v > p[b] { i } else { b })
}

/// Which head a question of the app's maps to, from its options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// The wake: plain send, wait, not_for_heimdall and the acknowledgement lines.
    Dispatch,
    Suggest,
    /// A screen-command check, with its marker line.
    Command(&'static str),
}

pub fn kind(q: &Value, classes: &HashMap<String, Vec<String>>) -> Result<Kind> {
    let criteria = q["criteria"].as_object().context("a question without options")?;
    let mut keys: Vec<&str> = criteria.keys().map(String::as_str).collect();
    keys.sort_unstable();
    if keys == ["no", "yes"] {
        return Ok(Kind::Suggest);
    }
    if keys == ["false_alarm", "unsure", "yes"] {
        let text = q["instructions"].as_str().unwrap_or_default().to_lowercase();
        return if text.contains("screenshot") {
            Ok(Kind::Command(MARK_SCREENSHOT))
        } else if text.contains("look at") {
            Ok(Kind::Command(MARK_LOOK))
        } else {
            bail!("this decider learned only the screenshot and look-at-screen checks")
        };
    }
    let lines = &classes["ack"];
    if ["send", "wait", "not_for_heimdall"].iter().all(|k| criteria.contains_key(*k))
        && lines.iter().filter(|l| l.as_str() != "none").all(|l| criteria.contains_key(l))
    {
        return Ok(Kind::Dispatch);
    }
    bail!("this decider has no head for a question with options {keys:?}")
}

/// The wake as one choice over the question's options. The decision head's three probabilities are kept as they are;
/// the whole send probability goes to one option, the acknowledgement head's pick (plain `send` for `none`), so the
/// app's grouped send (plain send plus every line) is the head's own and its argmax is the head's.
pub fn dispatch_answer(q: &Value, h: &Heads, classes: &HashMap<String, Vec<String>>) -> Result<Value> {
    let dec = &h.probs["decision"];
    let names = &classes["decision"];
    let p = |n: &str| names.iter().position(|x| x == n).map(|i| dec[i]).context("decision class");
    let (send, wait, not) = (p("send")?, p("wait")?, p("not_for_heimdall")?);
    let ack = &h.probs["ack"];
    let line = &classes["ack"][argmax(ack)];
    let send_option = if line == "none" { "send".to_string() } else { line.clone() };
    let criteria = q["criteria"].as_object().context("options")?;
    if !criteria.contains_key(&send_option) {
        bail!("the acknowledgement {send_option:?} is not one of the question's options");
    }
    let mut dist = Map::new();
    for k in criteria.keys() {
        let v = match k.as_str() {
            "wait" => wait,
            "not_for_heimdall" => not,
            k if k == send_option => send,
            _ => 0.0,
        };
        dist.insert(k.clone(), json!(v));
    }
    let choice = if MODEL_ORDER {
        match names[argmax(dec)].as_str() {
            "send" => send_option,
            other => other.to_owned(),
        }
    } else { match argmax(&[send, wait, not]) {
        0 => send_option,
        1 => "wait".into(),
        _ => "not_for_heimdall".into(),
    } };
    Ok(json!({"choice": choice, "probabilities": Value::Object(dist)}))
}

/// A two- or three-way head as the question's choice, in the head's class names.
pub fn head_answer(q: &Value, probs: &[HeadScore], names: &[String]) -> Result<Value> {
    let criteria = q["criteria"].as_object().context("options")?;
    let mut dist = Map::new();
    for k in criteria.keys() {
        let p = names
            .iter()
            .position(|n| n == k)
            .map(|i| probs[i])
            .unwrap_or(0.0 as HeadScore);
        dist.insert(k.clone(), json!(p));
    }
    Ok(json!({"choice": names[argmax(probs)], "probabilities": Value::Object(dist)}))
}

