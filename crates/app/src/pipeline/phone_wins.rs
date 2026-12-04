//! The phone's live microphone wins over the Mac's (night 1128, lane E). "I don't think the phone
//! works, um, especially when I'm close to the microphone… I don't know if you just hear me from the MacBook
//! microphone or maybe my phone is registering the sound". With his live mic toggled on near the Mac, the Mac's
//! microphone finished each line first, `heard_twice` let that first final win and archived the phone's copy, and he
//! was answered at the Mac.
//!
//! - **Held for the phone.** While an open phone stream hears him (`phone_mic::hears_him`: a voiced chunk, not echo,
//!   fed within `HOLDS_FRESH`), a final from a Mac microphone that the Mac counts as his (`owner_line`) and that no
//!   earlier phone final already covers is held here, for at most `HOLD`, instead of going on.
//! - **The Mac's voice verdict wins** (review 28 Nov, item 1): the phone's copy of a Mac line judged not his (another
//!   voice, a room guest) carries the Mac's verdict, so a guest saying "Heimdall, send it" near his open phone mic never
//!   becomes his words. A line judged not his is never held.
//! - **A phone line is his only once a voice check says so** (night 1130, bug note 2026-11-29T00-19-22). The phone's
//!   own audio is judged by his print like the Mac's primary microphone (mic_voice.rs `voice_judged`, its own set per
//!   phone microphone); the Mac's verdict on its copy of the same words verifies it too, and wins either way. Why both:
//!   the phone's own check covers the phone alone (away from the Mac, or the Mac hearing nothing), the Mac's covers a
//!   short or quiet phone line the print could not judge on the phone's audio. A phone line that came first with no
//!   verdict of its own waits, at most `HOLD`, for the Mac's copy while the Mac's microphone is still hearing that
//!   speech; then it goes on with whatever verdict it has (none: not his, context only). A line the phone's check
//!   verified never waits, so his verified turns lose no time.
//! - **Order is kept** (review 28 Nov, item 4). While an older line is held, every later line (phone or Mac) waits
//!   behind it; the phone's copy takes the place of the Mac line it won over.
//! - **The phone's copy wins.** A phone final that is the same speech (`heard_twice::same_line`) archives each held
//!   Mac final as `heard_on_another_microphone`, `same_as` the phone's line, which goes on as the phone's: its wake is a
//!   phone turn (`turn_begin`), and the reply goes to the phone. A phone final that came first makes the Mac's copy a
//!   plain `heard_twice` copy, as before.
//! - **Nothing is lost.** A held Mac final no phone final matched within `HOLD` (the phone in a pocket hearing him but
//!   its line not transcribed, a link that dropped) goes on as the Mac's, `HOLD` late, through the normal path.
//! - A press (`phone_mic::holds_mic`) and a phone turn still gate the Mac outright (`remote::phone_holds_mic`). With no
//!   stream, or one that hears nothing, nothing is held: the Mac's microphones (and AirPods on the Mac) work as before.
//!
//! **Which microphone listens** (`mic_source`, PROTOCOL.md in HeimdallPhone): the phone's while a stream's audio joins
//! the capture, else the Mac's primary microphone, else `off`; published to the bridge on every change and given to
//! every new event client first (`remote::Current`).
use super::*;
use std::time::{Duration, Instant};

/// The longest a Mac final waits for the phone's copy. The phone's audio reaches the capture ~0.1–0.3 s after the
/// Mac's and goes through the same transcription, so its final follows within about a second.
pub(crate) const HOLD: Duration = Duration::from_secs(3);

/// A line in the queue: a Mac final waiting for the phone's copy until `due`, or (`due: None`) a line that only waits
/// for the older lines ahead of it.
struct Held {
    due: Option<Instant>,
    final_: AgentFinal,
}

#[derive(Default)]
pub(crate) struct PhoneWins {
    /// Lines held, oldest first: Mac finals waiting for the phone's copy, and the later lines queued behind them.
    held: VecDeque<Held>,
    /// A held final is being released: it is not held again.
    releasing: bool,
    /// The last `mic_source` published.
    last: Option<serde_json::Value>,
}

impl Pipeline {
    /// `admit_agent_final`'s first step: `None` when this final was held for the phone's copy, queued behind an older
    /// held line, or settled here; otherwise the final, to go on. A phone final first settles the Mac finals it repeats.
    pub(super) fn phone_wins_take(&mut self, final_: AgentFinal, gated: bool) -> Result<Option<AgentFinal>> {
        self.phone_wins_take_at(final_, gated, Instant::now())
    }
    pub(super) fn phone_wins_take_at(&mut self, final_: AgentFinal, gated: bool, now: Instant) -> Result<Option<AgentFinal>> {
        if !self.user_source(&final_.source) || self.phone_wins.releasing { return Ok(Some(final_)); }
        if self.phone_source(&final_.source) {
            // Review 28 Nov (item 1): its copy of a Mac line the Mac judged not his (a guest in the room saying
            // "Heimdall, send it") carries that verdict; it never goes on as the user's words. Night 1130: a Mac line his
            // print verified verifies the phone's copy.
            let mac = self.phone_wins_mac_verdict(&final_);
            if let Some(v) = &mac {
                eprintln!("phone mic: the phone's {} repeats a Mac line judged {v:?}; it keeps that verdict", final_.observation.id);
                self.phone_wins_apply(&final_.observation.id, v.clone());
            }
            let first = self.phone_wins_settle(&final_)?;
            // ---- night1130 voice-identity: phone first, no verdict of its own yet, the Mac's copy still on its way. ----
            if first.is_none() && mac.is_none() && self.phone_wins_awaits_mac(&final_) {
                eprintln!("phone mic: the phone's {} has no voice verdict; held up to {} s for the Mac's copy", final_.observation.id, HOLD.as_secs());
                self.phone_wins.held.push_back(Held { due: Some(now + HOLD), final_ });
                return Ok(None);
            }
            // ---- end night1130 voice-identity ----
            // Review 28 Nov (item 4): order is kept. The phone's copy takes the place of the first Mac line it won
            // over; a new phone line queues behind every older held line.
            let at = first.unwrap_or(self.phone_wins.held.len());
            // First in line with nothing ready behind it: it goes on now, as before.
            if at == 0 && self.phone_wins.held.front().is_none_or(|h| h.due.is_some_and(|d| d > now)) { return Ok(Some(final_)); }
            self.phone_wins.held.insert(at, Held { due: None, final_ });
            return self.phone_wins_release(now).map(|()| None);
        }
        // ---- night1130 voice-identity: the Mac's copy of a phone line that waits for it gives its verdict; the phone's
        // line goes on now and this copy right behind it (archived there as the phone's copy, `heard_twice`, or as a
        // phone turn's Mac copy when gated). ----
        let waiting: Vec<usize> = (0..self.phone_wins.held.len()).filter(|&i| {
            let h = &self.phone_wins.held[i];
            h.due.is_some() && self.phone_source(&h.final_.source) && phone_wins_same(&h.final_, &final_)
        }).collect();
        if !waiting.is_empty() {
            let verdict = self.phone_wins_verdict_of(&final_.observation.id);
            for i in waiting {
                let id = self.phone_wins.held[i].final_.observation.id.clone();
                eprintln!("phone mic: the Mac's {} gives the waiting phone line {id} its verdict ({verdict:?})", final_.observation.id);
                if let Some(v) = &verdict { self.phone_wins_apply(&id, v.clone()); }
                self.phone_wins.held[i].due = None;
            }
            self.phone_wins.held.push_back(Held { due: None, final_ });
            return self.phone_wins_release(now).map(|()| None);
        }
        // ---- end night1130 voice-identity ----
        if gated { return Ok(Some(final_)); }
        // Night 1130: the wait below is for any line of his microphone no check called someone else's: the phone's own
        // check may verify a line the Mac's could not.
        let owner = self.his_mic_line(&final_.source, &final_.observation.id);
        if !owner {
            // A queued phone copy of a line the Mac judged not his carries the Mac's verdict.
            let line = self.line_voice(&final_.observation.id).cloned();
            let copies: Vec<String> = self.phone_wins.held.iter()
                .filter(|h| self.phone_source(&h.final_.source) && phone_wins_same(&h.final_, &final_))
                .map(|h| h.final_.observation.id.clone()).collect();
            if let Some(line) = line { for id in copies { self.note_line_voice(&id, line.clone()); } }
        }
        // Only a line the Mac counts as his waits for the phone's copy (the user's default: the Mac's verdict wins). The
        // phone's copy already here (`heard_twice`) or queued makes this one a plain copy.
        let wait = owner && crate::phone_mic::hears_him()
            && self.heard_twice.earlier(&final_.source, final_.start, final_.end, &final_.observation.text).is_none()
            && !self.phone_wins.held.iter().any(|h| self.phone_source(&h.final_.source) && phone_wins_same(&h.final_, &final_));
        if !wait {
            if self.phone_wins.held.is_empty() { return Ok(Some(final_)); }
            eprintln!("phone mic: {} heard {} behind an older held line; it waits its turn", final_.source, final_.observation.id);
            self.phone_wins.held.push_back(Held { due: None, final_ });
            return self.phone_wins_release(now).map(|()| None);
        }
        eprintln!("phone mic: {} heard {} at the Mac while the phone hears him; held up to {} s for the phone's copy",
            final_.source, final_.observation.id, HOLD.as_secs());
        self.phone_wins.held.push_back(Held { due: Some(now + HOLD), final_ });
        Ok(None)
    }
    /// The voice the Mac gave a Mac line `p` repeats, when it said something: not his (another voice, or a room
    /// guest), or his as his print verified it (night 1130).
    fn phone_wins_mac_verdict(&self, p: &AgentFinal) -> Option<MacVerdict> {
        let earlier = self.heard_twice.same_speech_ids(&p.source, p.start, p.end, &p.observation.text);
        earlier.iter().rev().find_map(|id| self.phone_wins_verdict_of(id)).or_else(|| self.phone_wins.held.iter()
            .filter(|h| !self.phone_source(&h.final_.source) && phone_wins_same(&h.final_, p))
            .find_map(|h| self.phone_wins_verdict_of(&h.final_.observation.id)))
    }
    // ---- night1130 voice-identity ----
    /// What the voice check said about the Mac line `id`, if anything.
    fn phone_wins_verdict_of(&self, id: &str) -> Option<MacVerdict> {
        match self.line_voice(id) {
            Some(l @ (mic_voice::Line::Unknown | mic_voice::Line::Guest(_))) => Some(MacVerdict::NotHis(l.clone())),
            _ if self.voice_verified(id) => Some(MacVerdict::Verified),
            _ => None,
        }
    }
    /// The Mac's verdict, given to the phone's line `id` (the Mac's wins over the phone's own).
    fn phone_wins_apply(&mut self, id: &str, v: MacVerdict) {
        match v {
            MacVerdict::NotHis(line) => {
                self.mic_voices_unverify(id);
                self.note_line_voice(id, line);
            }
            MacVerdict::Verified => {
                self.note_line_voice(id, mic_voice::Line::Owner);
                self.note_verified(id);
            }
        }
    }
    /// A phone line `p` with no verdict that says it is his, while a Mac copy of it may still come: the rule is on, and
    /// the Mac's primary microphone has speech open that began before `p` ended (its final not in yet).
    fn phone_wins_awaits_mac(&self, p: &AgentFinal) -> bool {
        self.voice_identity_on() && !self.owner_line(&p.source, &p.observation.id)
            && !matches!(self.line_voice(&p.observation.id), Some(mic_voice::Line::Guest(_)))
            && self.active.iter().any(|(src, u)| self.primary_mic(src) && u.start <= p.end)
    }
    // ---- end night1130 voice-identity ----
    /// The phone's final `p`: every held Mac final waiting for it that is the same speech is the phone's copy,
    /// archived. The queue position of the first one, if any.
    fn phone_wins_settle(&mut self, p: &AgentFinal) -> Result<Option<usize>> {
        let mut first = None;
        let mut kept = VecDeque::new();
        let mut won = vec![];
        for h in std::mem::take(&mut self.phone_wins.held) {
            if h.due.is_some() && !self.phone_source(&h.final_.source) && phone_wins_same(&h.final_, p) {
                if first.is_none() { first = Some(kept.len()); }
                won.push(h.final_);
            } else {
                kept.push_back(h);
            }
        }
        self.phone_wins.held = kept;
        for m in won {
            eprintln!("phone mic: the phone's {} wins; the Mac's copy {} ({}) archived", p.observation.id, m.observation.id, m.source);
            self.heard_twice.copies.insert(m.observation.id.clone());
            let mut record = serde_json::json!({"status":"heard_on_another_microphone","same_as":p.observation.id,"phone_won":true,"given_to_agent":false,"would_wake":false});
            if let Some(e) = &m.audio_error { record["audio_error"] = serde_json::json!(e); }
            self.decisions += 1; // A completed disposition, without inference.
            self.index.record(&m.observation, &m.source, m.start, m.end, &m.words, &m.notes, &record)?;
            crate::diagnostics::event_stream(&serde_json::json!({"event":"final","dry_run":self.settings.dry_run,"id":m.observation.id,"source":m.observation.source,"speaker":m.observation.speaker,"text":m.observation.text,"decision":record,"would_wake":false}));
        }
        Ok(first)
    }
    /// From every worker event and the live loop's tick: held Mac finals past `HOLD` go on as the Mac's, and
    /// `mic_source` is published when it changed.
    pub fn phone_wins_tick(&mut self) {
        if let Err(e) = self.phone_wins_tick_at(Instant::now()) { self.note_line(&format!("Phone mic: {e:#}")); }
    }
    pub(super) fn phone_wins_tick_at(&mut self, now: Instant) -> Result<()> {
        let first = self.phone_wins_release(now);
        let now_src = self.listening_mic();
        if self.phone_wins.last.as_ref() != Some(&now_src) {
            eprintln!("phone mic: listening on {}", now_src);
            crate::remote::publish("mic_source", now_src.clone());
            self.phone_wins.last = Some(now_src);
        }
        first
    }
    /// The queue's front goes on while it is ready: a line queued behind one that left, or a Mac final whose wait for
    /// the phone's copy is over. A line still waiting keeps every later line behind it.
    fn phone_wins_release(&mut self, now: Instant) -> Result<()> {
        let mut first = Ok(());
        while self.phone_wins.held.front().is_some_and(|h| h.due.is_none_or(|d| d <= now)) {
            let h = self.phone_wins.held.pop_front().expect("front");
            if h.due.is_some() && self.phone_source(&h.final_.source) {
                eprintln!("phone mic: no Mac copy of {} in {} s; the phone's line goes on with no voice verdict", h.final_.observation.id, HOLD.as_secs());
            } else if h.due.is_some() {
                eprintln!("phone mic: no phone copy of {} in {} s; the Mac's line goes on", h.final_.observation.id, HOLD.as_secs());
            }
            self.phone_wins.releasing = true;
            let r = self.give_to_agent(h.final_);
            self.phone_wins.releasing = false;
            if first.is_ok() { first = r; }
        }
        first
    }
    /// Which microphone Heimdall listens with now: `{mic:"phone", name, kind, stream, mode}` while the phone's stream
    /// joins the capture, `{mic:"mac", name}` (the primary microphone) while Listening runs, else `{mic:"off"}`.
    pub(crate) fn listening_mic(&self) -> serde_json::Value {
        if let Some((stream, name, kind, mode)) = crate::phone_mic::listening_stream() {
            return serde_json::json!({"mic": "phone", "name": name, "kind": kind, "stream": stream, "mode": mode});
        }
        match self.sources.iter().find(|(id, _)| self.primary_mic(id)) {
            Some((_, info)) => serde_json::json!({"mic": "mac", "name": display_name(info)}),
            None => serde_json::json!({"mic": "off"}),
        }
    }
    #[cfg(test)]
    pub(crate) fn phone_wins_held(&self) -> usize { self.phone_wins.held.len() }
}

/// What the Mac's voice check said about its copy of a phone line (night 1130).
#[derive(Clone, Debug)]
enum MacVerdict {
    NotHis(mic_voice::Line),
    Verified,
}

/// Two finals are the same speech (`heard_twice::same_line`).
fn phone_wins_same(a: &AgentFinal, b: &AgentFinal) -> bool {
    heard_twice::same_line((a.start, a.end, &a.observation.text), (b.start, b.end, &b.observation.text))
}
