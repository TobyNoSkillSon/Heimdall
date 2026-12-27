use speak::{Audio, AudioOutput, SpeechQueue, Synthesizer};
use std::{
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};
#[test]
fn polish_frontend_and_chunking() {
    assert_eq!(
        speak::preprocess_text("Zażółć gęślą jaźń", "pl").unwrap(),
        "<pl>Zaz\u{307}o\u{301}łc\u{301} ge\u{328}s\u{301}la\u{328} jaz\u{301}n\u{301}.</pl>"
    );
    assert!(speak::preprocess_text("hi", "invalid").is_err());
    assert_eq!(
        speak::chunk_text("One. Two.", Some(5)),
        vec!["One.", "Two."]
    );
}
struct FakeSynth;
impl Synthesizer for FakeSynth {
    fn synthesize(&mut self, _: &str, _: &str, cancel: &dyn Fn() -> bool) -> anyhow::Result<Audio> {
        for _ in 0..20 {
            if cancel() {
                anyhow::bail!("cancelled")
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        Ok(Audio {
            samples: vec![0.1; 441],
            sample_rate: 44100,
            first_audio_ms: 20.,
            synthesis_ms: 20.,
        })
    }
}
struct Sink(Arc<AtomicUsize>);
impl AudioOutput for Sink {
    fn output(&mut self, _: &Audio, cancel: &dyn Fn() -> bool) -> anyhow::Result<()> {
        if !cancel() {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
        Ok(())
    }
}
#[test]
fn queue_submission_and_interrupt() {
    let count = Arc::new(AtomicUsize::new(0));
    let queue = SpeechQueue::new(FakeSynth, Sink(count.clone()));
    queue.speak("first", "en").unwrap();
    queue.speak("second", "pl").unwrap();
    queue.interrupt();
    assert!(queue.speak("bad", "de").is_err());
    let fresh=queue.speak("fresh", "en").unwrap();
    loop {
        match queue.events.recv_timeout(Duration::from_secs(2)).unwrap() {
            speak::SpeechEvent::Complete {job,..} if job==fresh=>break,
            speak::SpeechEvent::Failed {job,error} if job==fresh=>panic!("fresh speech failed: {error}"),
            _=>{},
        }
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
}
#[test]
fn offline_sink_retains_every_chunk() {
    let path = std::env::temp_dir().join(format!("heimdall-speech-{}.wav", std::process::id()));
    let mut sink = speak::WavOutput::new(&path);
    let a = Audio {
        samples: vec![0.1; 123],
        sample_rate: 44100,
        first_audio_ms: 0.,
        synthesis_ms: 0.,
    };
    sink.output(&a, &|| false).unwrap();
    sink.output(&a, &|| false).unwrap();
    let mut reader = hound::WavReader::open(&path).unwrap();
    assert_eq!(reader.duration(), 246);
    assert_eq!(reader.spec().sample_rate, a.sample_rate);
    assert!(reader.samples::<f32>().map(|s|s.unwrap().to_bits()).eq(a.samples.iter().cycle().take(246).map(|s|s.to_bits())));
    drop(reader);
    drop(sink);
    std::fs::remove_file(path).unwrap();
}
