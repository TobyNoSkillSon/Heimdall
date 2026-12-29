//! The phone's live microphone wins over the Mac's (night 1128, lane E). Toby, 28 Nov 15:04: "I don't think the phone
//! works, um, especially when I'm close to the microphone… I don't know if you just hear me from the MacBook
//! microphone or maybe my phone is registering the sound". With his live mic toggled on near the Mac, the Mac's
//! microphone finished each line first, `heard_twice` let that first final win and archived the phone's copy, and he
//! was answered at the Mac.
//!
//! - **Held for the phone.** While an open phone stream hears him (`phone_mic::hears_him`: a voiced chunk, not echo,
//!   fed within `HOLDS_FRESH`), a final from a Mac microphone that the Mac counts as his (`toby_line`) and that no
//!   earlier phone final already covers is held here, for at most `HOLD`, instead of going on.
//! - **The Mac's voice verdict wins** (review 28 Nov, item 1): the phone's copy of a Mac line judged not his (another
//!   voice, a room guest) carries the Mac's verdict, so a guest saying "Heimdall, send it" near his open phone mic never
//!   becomes his words. A line judged not his is never held.
//! - **A phone line is his only once a voice check says so** (night 1130, bug note 2026-11-29T00-19-22). The phone's
//!   own audio is judged by his print like the Mac's primary microphone (mic_voice.rs `voice_judged`, its own set per
//!   phone microphone); the Mac's verdict on its copy of the same words verifies it too. Only the Mac's primary
//!   microphone's copy counts (review 14 Dec: never an earlier phone stream's line after a reconnect), and "not his"
//!   from any check wins: the Mac's "his" never overrides a "not his", the Mac's "not his" overrides the phone's "his". Why both:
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
//! **Which microphone listens** (`mic_source`, PROTOCOL.md in HeimdallRemote): the phone's while a stream's audio joins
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
    /// A test's synthetic clock for every hold and release (`phone_wins_now`); the live path reads `Instant::now`.
    #[cfg(test)]
    pub(crate) clock: Option<Instant>,
}

impl Pipeline {
    /// `admit_agent_final`'s first step: `None` when this final was held for the phone's copy, queued behind an older
    /// held line, or settled here; otherwise the final, to go on. A phone final first settles the Mac finals it repeats.
    pub(super) fn phone_wins_take(&mut self, final_: AgentFinal, gated: bool) -> Result<Option<AgentFinal>> {
        let now = self.phone_wins_now();
        self.phone_wins_take_at(final_, gated, now)
    }
    /// Now, for holds and releases: a test's synthetic clock when one is set (phone_wins_tests.rs), else the real one.
    fn phone_wins_now(&self) -> Instant {
        #[cfg(test)]
        if let Some(t) = self.phone_wins.clock { return t; }
        Instant::now()
    }
    pub(super) fn phone_wins_take_at(&mut self, final_: AgentFinal, gated: bool, now: Instant) -> Result<Option<AgentFinal>> {
        if !self.user_source(&final_.source) || self.phone_wins.releasing { return Ok(Some(final_)); }
        if self.phone_source(&final_.source) {
            // Review 28 Nov (item 1): its copy of a Mac line the Mac judged not his (a guest in the room saying
            // "Heimdall, send it") carries that verdict; it never goes on as Toby's words. Night 1130: a Mac line his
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
        // Review 14 Dec: only the Mac's primary microphone judges a voice (mic_voice.rs `voice_judged`); another Mac
        // microphone's copy has no verdict to give and must not end the wait for the primary's. It queues behind.
        let primary = self.primary_mic(&final_.source);
        let waiting: Vec<usize> = (0..self.phone_wins.held.len()).filter(|&i| {
            let h = &self.phone_wins.held[i];
            primary && h.due.is_some() && self.phone_source(&h.final_.source) && phone_wins_same(&h.final_, &final_)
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
        // Night 1130: the wait below is for any line of his microphone no check called someone else's: the phone's own
        // check may verify a line the Mac's could not.
        let toby = self.his_mic_line(&final_.source, &final_.observation.id);
        // A queued phone copy of a line the Mac's primary microphone judged not his carries the Mac's verdict. Review
        // 14 Dec: a gated Mac final too (a phone turn began while an older line was held): it went on before this step
        // and left the queued phone copy with the phone's own verdict, a guest's words with his authority.
        if !toby && primary {
            let line = self.line_voice(&final_.observation.id).cloned();
            let copies: Vec<String> = self.phone_wins.held.iter()
                .filter(|h| self.phone_source(&h.final_.source) && phone_wins_same(&h.final_, &final_))
                .map(|h| h.final_.observation.id.clone()).collect();
            // Audit 14 Dec: through `phone_wins_apply`, so a verification the phone's own check gave its copy goes too
            // (Loki and the label read `voice_verified` directly; the Mac's verdict wins either way).
            if let Some(line) = line { for id in copies { self.phone_wins_apply(&id, MacVerdict::NotHis(line.clone())); } }
        }
        if gated { return Ok(Some(final_)); }
        // Only a line the Mac counts as his waits for the phone's copy (Toby's default: the Mac's verdict wins). The
        // phone's copy already here (`heard_twice`) or queued makes this one a plain copy.
        let wait = toby && crate::phone_mic::hears_him()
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
    /// guest), or his as his print verified it (night 1130). Review 14 Dec: only the Mac's primary microphone's copies
    /// count (an earlier phone stream's line after a reconnect, or an extra Mac microphone's, never authorises `p`), and
    /// when its copies disagree, not his wins: a later copy his print verified never overrides an earlier one judged
    /// someone else's.
    fn phone_wins_mac_verdict(&self, p: &AgentFinal) -> Option<MacVerdict> {
        let earlier = self.heard_twice.mac_primary_ids(&p.source, p.start, p.end, &p.observation.text);
        let held = self.phone_wins.held.iter()
            .filter(|h| self.primary_mic(&h.final_.source) && phone_wins_same(&h.final_, p))
            .map(|h| h.final_.observation.id.clone());
        let verdicts: Vec<MacVerdict> = earlier.into_iter().chain(held).filter_map(|id| self.phone_wins_verdict_of(&id)).collect();
        verdicts.iter().rev().find(|v| matches!(v, MacVerdict::NotHis(_))).or(verdicts.last()).cloned()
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
            // Review 14 Dec: a verdict that already called the line someone else's (the phone's own check, or another
            // Mac copy) stands; only a line no check judged is verified by the Mac's copy.
            MacVerdict::Verified if matches!(self.line_voice(id), Some(mic_voice::Line::Unknown | mic_voice::Line::Guest(_))) => {
                eprintln!("phone mic: {id} was judged not his; the Mac's verification of its copy does not override that");
            }
            MacVerdict::Verified => {
                self.note_line_voice(id, mic_voice::Line::Owner);
                self.note_verified(id);
            }
        }
    }
    /// A phone line `p` with no verdict, while a Mac copy of it may still come: the rule is on, no check verified or
    /// judged it (review 14 Dec: a line judged not his, `Unknown` or a guest, gains nothing from the Mac's copy, which
    /// may no longer verify it), the Mac's primary microphone has speech open that began before `p` ended (its final
    /// not in yet), and no copy of `p` from the Mac's primary microphone is already in (audit 14 Dec: that copy came and
    /// gave what verdict it had; the speech open now is his next line, and waiting for it only kept `p`, and every line
    /// behind it, back by `HOLD`). Review 14 Dec: only the primary's copy ends the wait; an earlier phone stream's line
    /// after a reconnect, or an extra Mac microphone's, carries no verdict.
    fn phone_wins_awaits_mac(&self, p: &AgentFinal) -> bool {
        self.voice_identity_on() && !self.toby_line(&p.source, &p.observation.id)
            && self.his_mic_line(&p.source, &p.observation.id)
            && self.active.iter().any(|(src, u)| self.primary_mic(src) && u.start <= p.end)
            && self.heard_twice.mac_primary_ids(&p.source, p.start, p.end, &p.observation.text).is_empty()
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
        let now = self.phone_wins_now();
        if let Err(e) = self.phone_wins_tick_at(now) { self.note_line(&format!("Phone mic: {e:#}")); }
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
            // Review 14 Dec: a reserved drop handed on while this line waited here (a QR read, promised files) that its
            // turn would take is still being screened (pipeline/drops.rs `awaits_reserved`). The line keeps its place,
            // every later line behind it, until the drop is written or its limit passes; the drop timer looks again
            // every `RECHECK` and resumes the queue (`phone_wins_resume`). Never a stand-in, never the drop alone.
            let (source, end) = self.phone_wins.held.front().map(|h| (h.final_.source.clone(), h.final_.end)).expect("front");
            if self.drops.awaits_reserved(&source, end, Instant::now()).is_some() { break; }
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
    /// The drop timer's look at the queue (pipeline/drops.rs `drop_tick`): a line that waited only for a reserved drop
    /// goes on once it is written, without waiting for the next worker event or tick.
    pub(super) fn phone_wins_resume(&mut self) -> Result<()> {
        let now = self.phone_wins_now();
        self.phone_wins_release(now)
    }
    /// Lines held here: a notch drop waiting on his words waits for them too (pipeline/drops.rs).
    pub(crate) fn phone_wins_held(&self) -> usize { self.phone_wins.held.len() }
}

/// What the Mac's voice check said about its copy of a phone line (night 1130).
#[derive(Clone, Debug)]
enum MacVerdict {
    NotHis(mic_voice::Line),
    Verified,
}

#[cfg(test)]
#[path = "tests/phone_wins_tests.rs"]
#[cfg(feature = "phone")]
mod phone_wins_tests;

/// Two finals are the same speech (`heard_twice::same_line`).
fn phone_wins_same(a: &AgentFinal, b: &AgentFinal) -> bool {
    heard_twice::same_line((a.start, a.end, &a.observation.text), (b.start, b.end, &b.observation.text))
}
