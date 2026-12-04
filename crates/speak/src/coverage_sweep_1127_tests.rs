//! Voice-drop sweep 27 Nov (`Assistant/Research/night-pass-2026-11-27/voice-drops.md`, bug notes 2026-11-27T13-08-22 and
//! 2026-11-27T19-28-10): the logged takes of the check faults since 26 Nov 04:39, each class with its own lines.
use super::*;
fn spoken(written: &str, heard: &str) -> Value {
    check(&crate::drama3::normalize(&crate::drama3::spell_symbols(written)), heard)
}
/// N1: a unit already said with a number of the sentence, said again with another number of it ("72 to 84% … to
/// around 75" heard "… around 75%", 27 Nov 13:06, three takes and the lighter voice; 15:00, two takes; 26 Nov 07:03).
#[test]
fn a_unit_carried_to_another_number_of_the_sentence_passes() {
    for (written, heard) in [
        ("Month starts across the later centuries went from about 72 to 84% and diplomacy jumped from 18 to around 75.",
         "Month starts across the later centuries went from about 72 to 84%, and diplomacy jumped from 18 to around 75%."),
        ("Month starts across the later centuries went from about 72 to 84% and diplomacy jumped from 18 to around 75.",
         "Month starts across the later centuries went from about 72 to 84 percent, and diplomacy jumped from 18 to around 75%."),
        ("Today alone month starts in the later centuries went from about 72 to 84%, and diplomacy from 18 to 75.",
         "Today Alone Month starts in the later centuries went from about 72 to 84%, and diplomacy from 18 to 75%."),
        ("After that, the decline is slow, around 1% a year until about 60.",
         "After that, the decline is slow, around 1% a year until about 60%."),
        ("The model takes 168 GB, the small one 46.", "The model takes 168 gigabytes, the small one 46 gigabytes."),
    ] {
        let v = spoken(written, heard);
        assert_eq!(v["accepted"], true, "{written} / {heard}: {v}");
    }
    // A unit the sentence never said is still a fault (12 Nov: "90 of the top 300" said "90 percent of the top 300";
    // 13 Nov: "battery at 80" said "80 percent"), and so is a carried unit that replaced a word or another unit.
    for (written, heard) in [
        ("It kept 90 of the top 300.", "It kept 90 percent of the top 300."),
        ("The battery is at 80.", "The battery is at 80%."),
        ("Disk use went from 40% to 45 GB.", "Disk use went from 40% to 45%."),
        ("It went from 72 to 84% and then to 75 gigabytes.", "It went from 72 to 84% and then to 75%."),
        // Night 1127 review: a unit carried onto a number that the sentence follows with a word is a changed figure.
        ("We kept 3 items, 10% of the list.", "We kept 3% items, 10% of the list."),
    ] {
        let v = spoken(written, heard);
        assert_eq!(v["accepted"], false, "{written} / {heard}: {v}");
    }
}
/// Number-heavy replies (bug note 2026-11-27T13-08-22: EU4 replies with "72 to 84 percent", "168 gigabytes", "46
/// gigabytes"): percentages, ranges, gigabytes and clock times, written as the agent writes them and heard as the
/// recognizer writes a faithful take, all pass.
#[test]
fn number_heavy_replies_pass_as_written() {
    for (written, heard) in [
        ("Month starts went from about 72 to 84 percent.", "Month starts went from about 72 to 84%."),
        ("Month starts went from about 72 to 84%.", "Month starts went from about 72 to 84 percent."),
        ("Month starts went from about 72-84%.", "Month starts went from about 72 to 84%."),
        ("Diplomacy jumped from 18% to 75%.", "Diplomacy jumped from 18 to 75%."),
        ("The full model needs 168 GB and the small one 46 GB.", "The full model needs 168 gigabytes and the small one 46 gigabytes."),
        ("The full model needs 168GB and the small one 46GB.", "The full model needs 168 GB and the small one 46 GB."),
        ("It used 2.5 GB of swap.", "It used 2.5 gigabytes of swap."),
        ("The run started at 13:06 and ended at 13:51.", "The run started at 13.06 and ended at 13.51."),
        ("The run started at 13:06 and ended at 13:51.", "The run started at 1306 and ended at 1351."),
        ("It costs $20 to $30 a month.", "It costs 20 to 30 dollars a month."),
        ("Accuracy went up 3.5% to 91.2%.", "Accuracy went up 3.5% to 91.2%."),
    ] {
        let v = spoken(written, heard);
        assert_eq!(v["accepted"], true, "{written} / {heard}: {v}");
    }
}
/// P1: a one- or two-letter Polish word written apart from the Polish word after it, heard as one word ("z Dukajem"
/// heard "Zdukayam", "Zudukaiam", "Zedukaiam", 27 Nov 17:31, three takes and the lighter voice; "Po piśmie" heard
/// "Popishmie" and "Poppischmier", 16:03 and 17:30, both to the lighter voice).
#[test]
fn a_short_polish_word_heard_joined_to_the_next_passes() {
    for (written, heard) in [
        ("Saying, let me talk to Dukaj or z Dukajem both work.", "Saying, let me talk to Dukaj or Zdukayam both work."),
        ("His books like Czarne oceany and Po piśmie go on the library shelf.", "His books like Czarne oceany and Popishmie go on the library shelf."),
    ] {
        let v = spoken(written, heard);
        assert_eq!(v["accepted"], true, "{written} / {heard}: {v}");
    }
    // A plain English pair stays two words ("a gain" heard "again" is not this rule's), and a Polish pair heard as
    // another word is still a fault.
    for (written, heard) in [
        ("Saying, let me talk to Dukaj or z Dukajem both work.", "Saying, let me talk to Dukaj or Zakopane both work."),
        ("His books like Czarne oceany and Po piśmie go on the library shelf.", "His books like Czarne oceany and Popular go on the library shelf."),
    ] {
        let v = spoken(written, heard);
        assert_eq!(v["accepted"], false, "{written} / {heard}: {v}");
    }
}
/// Review of the last resort: a take that changed a number or a negation, or lost most of the sentence, is never said
/// in Jarvis's voice; a misheard or slightly cut one is.
#[test]
fn the_last_resort_never_keeps_a_changed_meaning() {
    let score = |written: &str, heard: &str| last_resort_score(&spoken(written, heard));
    assert_eq!(score("Don't delete the backup.", "Delete the backup."), None);
    assert_eq!(score("It came to 84 in the end.", "It came to 48 in the end."), None);
    assert_eq!(score("This one is truly broken and needs a fix.", "This."), None);
    assert!(score("To nie ty się przyzwyczaiłeś do angielskiego, to one cię sformatowały.",
        "To nie ty się przyzwyczaiłeś do angielskiego, to one cię formatowały.").is_some());
    assert!(score("Food comes first whether calories are met.", "Food comes first, where the calories are met.").is_some());
}
