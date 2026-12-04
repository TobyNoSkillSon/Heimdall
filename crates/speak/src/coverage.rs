//! Word alignment with protected meaning and repeated-phrase rejection.
use serde_json::{json, Value};
use std::collections::HashSet;
use unicode_normalization::UnicodeNormalization;
/// Calibrated on retained complete takes and ASR-confirmed damaged variants.
/// See docs/personal/drama3-integration.md for the measured separation and false retry.
pub const MAX_WORD_ERROR_RATE: f64 = 0.05;
fn number(word: &str) -> Option<u32> {
    let value = match word {
        "zero" | "zerowy" => 0,
        "one" | "jeden" | "jedna" | "jedno" | "pierwszego" => 1,
        "two" | "dwa" | "dwie" | "drugiego" => 2,
        "three" | "trzy" | "trzeciego" => 3,
        "four" | "cztery" | "czwartego" => 4,
        "five" | "pięć" | "piątego" => 5,
        "six" | "sześć" | "szóstego" => 6,
        "seven" | "siedem" | "siódmego" => 7,
        "eight" | "osiem" | "ósmego" => 8,
        "nine" | "dziewięć" | "dziewiątego" => 9,
        "ten" | "dziesięć" | "dziesiątego" => 10,
        "eleven" | "jedenaście" | "jedenastego" => 11,
        "twelve" | "dwanaście" | "dwunastego" => 12,
        "thirteen" | "trzynaście" | "trzynastego" => 13,
        "fourteen" | "czternaście" | "czternastego" => 14,
        "fifteen" | "piętnaście" | "piętnastego" => 15,
        "sixteen" | "szesnaście" | "szesnastego" => 16,
        "seventeen" | "siedemnaście" | "siedemnastego" => 17,
        "eighteen" | "osiemnaście" | "osiemnastego" => 18,
        "nineteen" | "dziewiętnaście" | "dziewiętnastego" => 19,
        "twenty" | "dwadzieścia" | "dwudziestego" => 20,
        "thirty" | "trzydzieści" | "trzydziestego" => 30,
        "forty" | "czterdzieści" => 40,
        "fifty" | "pięćdziesiąt" => 50,
        "sixty" | "sześćdziesiąt" => 60,
        "seventy" | "siedemdziesiąt" => 70,
        "eighty" | "osiemdziesiąt" => 80,
        "ninety" | "dziewięćdziesiąt" => 90,
        _ => return polish_number(word).or_else(|| word.parse().ok()),
    };
    Some(value)
}
/// Stems of the Polish ordinals 1st to 90th ("piąt-y", "dwudziest-ej"), the value each stands for.
const POLISH_ORDINALS: [(&str, u32); 27] = [
    ("pierwsz", 1), ("drug", 2), ("trzec", 3), ("czwart", 4), ("piąt", 5), ("szóst", 6), ("siódm", 7), ("ósm", 8),
    ("dziewiąt", 9), ("dziesiąt", 10), ("jedenast", 11), ("dwunast", 12), ("trzynast", 13), ("czternast", 14),
    ("piętnast", 15), ("szesnast", 16), ("siedemnast", 17), ("osiemnast", 18), ("dziewiętnast", 19), ("dwudziest", 20),
    ("trzydziest", 30), ("czterdziest", 40), ("pięćdziesiąt", 50), ("sześćdziesiąt", 60), ("siedemdziesiąt", 70),
    ("osiemdziesiąt", 80), ("dziewięćdziesiąt", 90),
];
/// Night 10–11 Nov voice-drop sweep, rows 7 and 8: a Polish number in any case, which the recognizer writes in digits
/// ("w pięciu do dziesięciu zdaniach" heard "w 5 do 10 zdaniach", "od sto dwudziestej sekundy" heard "od 120
/// sekundy"; 10 Nov 09:52 and 09:54: both sentences went to the lighter voice). Cardinals in their other cases
/// ("pięciu", "dwóch", "trzema", "dwudziestu", "pięćdziesięciu") and ordinals in every gender and case ("piąty",
/// "dwudziestej", "trzeciego"), each as its value. A compound ("sto dwudziestej", "dwudziestego pierwszego") is
/// joined by `spelled` as any other.
fn polish_number(word: &str) -> Option<u32> {
    let value = match word {
        "jednego" | "jednej" | "jednemu" | "jednym" | "jedną" => 1,
        "dwóch" | "dwu" | "dwom" | "dwóm" | "dwoma" | "dwiema" | "dwaj" | "dwoje" | "dwojga" => 2,
        "trzech" | "trzem" | "trzema" | "trzej" | "troje" | "trojga" => 3,
        "czterech" | "czterem" | "czterema" | "czterej" | "czworo" | "czworga" => 4,
        "pięciu" | "pięcioma" => 5,
        "sześciu" | "sześcioma" => 6,
        "siedmiu" | "siedmioma" => 7,
        "ośmiu" | "ośmioma" => 8,
        "dziewięciu" | "dziewięcioma" => 9,
        "dziesięciu" | "dziesięcioma" => 10,
        "pięćdziesięciu" | "pięćdziesięcioma" => 50,
        "sześćdziesięciu" | "sześćdziesięcioma" => 60,
        "siedemdziesięciu" | "siedemdziesięcioma" => 70,
        "osiemdziesięciu" | "osiemdziesięcioma" => 80,
        "dziewięćdziesięciu" | "dziewięćdziesięcioma" => 90,
        _ => {
            // An ordinal's ending, hard or soft stem ("piąt-ego", "trzec-iego", "drug-iej"); and the "-naście" and
            // "-dzieści" cardinals' other cases, which share the ordinal's stem ("piętnast-u", "dwudziest-oma").
            const ENDINGS: [&str; 20] = ["y", "i", "a", "ia", "e", "ie", "ego", "iego", "emu", "iemu", "ym", "im", "ej", "iej", "ą", "ią", "ych", "ich", "ymi", "imi"];
            return POLISH_ORDINALS.iter().find_map(|&(stem, n)| {
                let ending = word.strip_prefix(stem)?;
                let cardinal = (11..=40).contains(&n) && stem.ends_with("st") && matches!(ending, "u" | "oma");
                (ENDINGS.contains(&ending) || cardinal).then_some(n)
            });
        }
    };
    Some(value)
}
/// Polish hundreds, each one word ("sześćset").
fn hundreds(word: &str) -> Option<u64> {
    Some(match word {
        "sto" => 100,
        "dwieście" => 200,
        "trzysta" => 300,
        "czterysta" => 400,
        "pięćset" => 500,
        "sześćset" => 600,
        "siedemset" => 700,
        "osiemset" => 800,
        "dziewięćset" => 900,
        // Their other cases ("od stu", "pięciuset"), and the ordinals ("setny", "dwusetnej").
        "stu" => 100,
        "dwustu" => 200,
        "trzystu" => 300,
        "czterystu" => 400,
        "pięciuset" => 500,
        "sześciuset" => 600,
        "siedmiuset" => 700,
        "ośmiuset" => 800,
        "dziewięciuset" => 900,
        _ => {
            const STEMS: [(&str, u64); 9] = [("setn", 100), ("dwusetn", 200), ("trzechsetn", 300), ("czterechsetn", 400), ("pięćsetn", 500), ("sześćsetn", 600), ("siedemsetn", 700), ("osiemsetn", 800), ("dziewięćsetn", 900)];
            return STEMS.iter().find_map(|&(stem, n)| {
                let ending = word.strip_prefix(stem)?;
                matches!(ending, "y" | "a" | "e" | "ego" | "emu" | "ym" | "ej" | "ą" | "ych" | "ymi").then_some(n)
            });
        }
    })
}
fn digits(word: &str) -> bool {
    !word.is_empty() && word.chars().all(|c| c.is_ascii_digit())
}
/// A thousand, spoken or abbreviated after a number ("20k").
fn thousand(word: &str) -> bool {
    matches!(word, "thousand" | "tysiąc" | "tysiące" | "tysięcy" | "tysiąca")
}
/// A number spelled in words at the start of `tokens`, below a million: its value and how many words it took ("six
/// hundred" 600, "a hundred and five" 105, "twenty one thousand" 21000, "sześćset" 600). Millions and billions stay
/// words, as the recognizer writes them ("600 million").
fn spelled(tokens: &[&str]) -> Option<(u64, usize)> {
    // Below a hundred: a tens word may take a unit ("twenty one").
    let below_hundred = |at: usize| -> Option<(u64, usize)> {
        let word = *tokens.get(at)?;
        if digits(word) {
            return None;
        }
        let mut n = number(word)? as u64;
        let mut used = 1;
        if (20..100).contains(&n) && n % 10 == 0 {
            if let Some(unit) = tokens.get(at + 1).filter(|w| !digits(w)).and_then(|w| number(w)).filter(|x| (1..10).contains(x)) {
                n += unit as u64;
                used = 2;
            }
        }
        Some((n, used))
    };
    let below_thousand = |at: usize| -> Option<(u64, usize)> {
        let mut used = 0;
        let mut value = None;
        if let Some(h) = tokens.get(at).and_then(|w| hundreds(w)) {
            value = Some(h);
            used = 1;
        } else if let Some((n, k)) = below_hundred(at).filter(|&(n, k)| (11..100).contains(&n) && n % 10 != 0 && tokens.get(at + k) == Some(&"hundred")) {
            // Night 11–12 Nov sweep: hundreds counted past ten, "fifteen hundred" (1500) and "twenty five hundred"
            // (2500), as the recognizer writes them in digits (11 Nov 10:14: "the best fifteen hundred" heard "1,500"
            // on all three takes sent the sentence to the lighter voice). A round tens word ("twenty hundred") is not
            // said this way.
            value = Some(n * 100);
            used = k + 1;
        } else if tokens.get(at + 1) == Some(&"hundred") {
            let leading = if tokens[at] == "a" { Some((1, 1)) } else { below_hundred(at).filter(|(n, used)| *used == 1 && (1..10).contains(n)) };
            if let Some((n, _)) = leading {
                value = Some(n * 100);
                used = 2;
            }
        } else if tokens.get(at) == Some(&"hundred") {
            value = Some(100);
            used = 1;
        }
        match value {
            Some(h) => {
                let and = usize::from(tokens.get(at + used) == Some(&"and") && below_hundred(at + used + 1).is_some());
                match below_hundred(at + used + and) {
                    Some((n, more)) if n < 100 => Some((h + n, used + and + more)),
                    _ => Some((h, used)),
                }
            }
            None => below_hundred(at),
        }
    };
    let (mut value, mut used) = match below_thousand(0) {
        Some(found) => found,
        None if tokens.first() == Some(&"a") && tokens.get(1).is_some_and(|w| thousand(w)) => (1, 1),
        None if tokens.first().is_some_and(|w| thousand(w)) => (1, 0),
        None => return None,
    };
    if tokens.get(used).is_some_and(|w| thousand(w)) {
        value *= 1000;
        used += 1;
        if let Some((n, more)) = below_thousand(used) {
            value += n;
            used += more;
        }
    }
    Some((value, used))
}
/// An English ordinal word as a number and its written suffix ("third" is 3 and "rd").
fn ordinal(word: &str) -> Option<(u32, &'static str)> {
    Some(match word {
        "first" => (1, "st"),
        "second" => (2, "nd"),
        "third" => (3, "rd"),
        "fourth" => (4, "th"),
        "fifth" => (5, "th"),
        "sixth" => (6, "th"),
        "seventh" => (7, "th"),
        "eighth" => (8, "th"),
        "ninth" => (9, "th"),
        "tenth" => (10, "th"),
        "eleventh" => (11, "th"),
        "twelfth" => (12, "th"),
        "thirteenth" => (13, "th"),
        "fourteenth" => (14, "th"),
        "fifteenth" => (15, "th"),
        "sixteenth" => (16, "th"),
        "seventeenth" => (17, "th"),
        "eighteenth" => (18, "th"),
        "nineteenth" => (19, "th"),
        "twentieth" => (20, "th"),
        "thirtieth" => (30, "th"),
        "fortieth" => (40, "th"),
        "fiftieth" => (50, "th"),
        "sixtieth" => (60, "th"),
        "seventieth" => (70, "th"),
        "eightieth" => (80, "th"),
        "ninetieth" => (90, "th"),
        _ => return None,
    })
}
/// A unit or currency the recognizer writes as a symbol or abbreviation, in one spelling for both sides ("GB" and
/// "gigabytes" are "gigabyte", "$" and "dollars" are "dollar"). Abbreviations count only after a number.
fn unit(word: &str, after_number: bool) -> Option<&'static str> {
    Some(match word {
        "$" | "dollar" | "dollars" | "usd" | "dolar" | "dolary" | "dolarów" | "dolara" => "dollar",
        "€" | "euro" | "euros" | "eur" => "euro",
        "£" | "pound" | "pounds" | "funt" | "funty" | "funtów" | "funta" => "pound",
        "degree" | "degrees" | "stopień" | "stopnie" | "stopni" | "stopnia" => "degrees",
        "celsjusza" => "celsius",
        "fahrenheita" => "fahrenheit",
        "%" | "percent" | "procent" => "percent",
        // The binary units are said "gigabytes" (`drama3::spell_symbols`; night 10–11 Nov sweep: "GiB" heard
        // "gigabytes" rejected 15 takes and sent five sentences to the lighter voice on 10 Nov 19:02–19:10).
        "gigabyte" | "gigabytes" | "gibibyte" | "gibibytes" => "gigabyte",
        "terabyte" | "terabytes" | "tebibyte" | "tebibytes" => "terabyte",
        "megabyte" | "megabytes" | "mebibyte" | "mebibytes" => "megabyte",
        "kilobyte" | "kilobytes" | "kibibyte" | "kibibytes" => "kilobyte",
        "gib" if after_number => "gigabyte",
        "tib" if after_number => "terabyte",
        "mib" if after_number => "megabyte",
        "kib" if after_number => "kilobyte",
        "millisecond" | "milliseconds" => "millisecond",
        // Night 11–12 Nov sweep: lengths and weights the recognizer abbreviates ("about 4 kilometres" heard "4 km", 11
        // Nov 10:39 and 10:48, four takes).
        "kilometre" | "kilometres" | "kilometer" | "kilometers" | "kilometr" | "kilometry" | "kilometrów" | "kilometra" => "kilometre",
        "centimetre" | "centimetres" | "centimeter" | "centimeters" | "centymetr" | "centymetry" | "centymetrów" => "centimetre",
        "millimetre" | "millimetres" | "millimeter" | "millimeters" | "milimetr" | "milimetry" | "milimetrów" => "millimetre",
        "kilogram" | "kilograms" | "kilogramy" | "kilogramów" => "kilogram",
        // Night 12–13 Nov sweep: "98 metres above sea level" and "a few hundred metres" heard "meters" (12 Nov 10:26 and
        // 11:24, four takes, one sentence to the lighter voice). `regional` needs a stem of three letters.
        "metre" | "metres" | "meter" | "meters" | "metr" | "metry" | "metrów" | "metra" => "metre",
        "km" if after_number => "kilometre",
        "cm" if after_number => "centimetre",
        "mm" if after_number => "millimetre",
        "kg" if after_number => "kilogram",
        "million" | "millions" | "milion" | "miliony" | "milionów" | "miliona" => "million",
        "billion" | "billions" | "miliard" | "miliardy" | "miliardów" | "miliarda" => "billion",
        "złoty" | "złote" | "złotych" | "złotego" | "złotówek" | "pln" => "złoty",
        "gb" | "gig" | "gigs" if after_number => "gigabyte",
        "tb" if after_number => "terabyte",
        "mb" if after_number => "megabyte",
        "kb" if after_number => "kilobyte",
        "ms" if after_number => "millisecond",
        "b" | "bn" if after_number => "billion",
        "mln" if after_number => "million",
        "zł" | "zl" if after_number => "złoty",
        // Voice-drop sweep 19 Nov (W9): "hertz" heard "Hz" and "decibels" heard "dB" after a number (15 and 16 Nov,
        // rejected and retried).
        "hertz" => "hertz",
        "decibel" | "decibels" => "decibel",
        "hz" if after_number => "hertz",
        "db" if after_number => "decibel",
        // "6 ch" is said "6 channel" (`drama3::spell_symbols`; 25-26 Oct: 12 takes rejected for "ch").
        "ch" if after_number => "channel",
        _ => return None,
    })
}
/// A unit abbreviation written straight after its number ("73GB", "600m", "20k"): split so the number and the unit
/// are compared apart. Other letter-digit words ("DFlash2", "M5", "21st") stay whole.
fn suffixed(token: &str) -> Option<(&str, &str)> {
    let at = token.find(|c: char| !c.is_ascii_digit())?;
    let (n, suffix) = token.split_at(at);
    // A clock hour with its "am"/"pm" (voice-drop sweep 19 Nov, W3: "7 PM … 10 PM" heard "7pm … 10pm" on all three
    // takes, 18 Nov 16:47, and the sentence went to the lighter voice).
    let clock = at <= 2 && matches!(suffix, "am" | "pm");
    (at > 0 && (unit(suffix, true).is_some() || clock || matches!(suffix, "m" | "k" | "x"))).then_some((n, suffix))
}
/// A web address's top-level name straight after its dot ("com" in "X.com"), ending there.
fn domain(after: &[char]) -> bool {
    const TOP: [&str; 15] = ["com", "org", "net", "io", "ai", "dev", "app", "co", "pl", "uk", "de", "eu", "gov", "edu", "tv"];
    let name: String = after.iter().take_while(|c| c.is_alphanumeric()).collect();
    TOP.contains(&name.as_str())
}
/// Two letters or more, then digits or letters, after a dot inside a token: a name's part ("T3.codes", "file.rs").
fn named_after_dot(after: &[char]) -> bool {
    let name: Vec<char> = after.iter().copied().take_while(|c| c.is_alphanumeric()).collect();
    name.len() >= 2 && name[..2].iter().all(|c| c.is_alphabetic()) && after.get(name.len()) != Some(&'.')
}
/// The words of `text` as they are spoken: lower case, punctuation dropped, numbers as digits ("twenty one" and
/// "21", "six hundred" and "600", "1,000" and "1000"), a currency symbol after its amount ("$20" is "20 dollar") and
/// units in one spelling (`unit`).
pub fn words(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.nfkc().flat_map(char::to_lowercase).collect();
    // A thousands separator is part of the number: the recognizer writes "1,000" for a spoken "thousand" (19 Oct:
    // read as "1 0" and the take was rejected).
    // So is a space between digit groups, as the agent writes "86 000" (22 Oct 21:31: heard "86,000", read as "86 0",
    // and all three Jarvis takes were rejected): only after a group of one to three digits, so "2026 100" stays two.
    let separator = |k: usize| {
        let group = chars[..k].iter().rev().take_while(|c| c.is_ascii_digit()).count();
        (chars[k] == ',' || (chars[k].is_whitespace() && (1..=3).contains(&group)))
            && group > 0
            && chars.len() >= k + 4
            && chars[k + 1..k + 4].iter().all(char::is_ascii_digit)
            && !chars.get(k + 4).is_some_and(char::is_ascii_digit)
    };
    let mut text = String::new();
    for k in (0..chars.len()).filter(|&k| !separator(k)) {
        match chars[k] {
            '$' | '€' | '£' | '%' => text.extend([' ', chars[k], ' ']),
            // A decimal point ("5.5", "v1.2") is its own token, so "$1.5 billion" keeps its decimals together.
            '.' if k > 0 && chars[k - 1].is_ascii_digit() && chars.get(k + 1).is_some_and(char::is_ascii_digit) => {
                text.push_str(" . ")
            }
            // The dot of a web address ("X.com") is said "dot", which the recognizer writes either way (25 Oct: "X.com"
            // heard "X dot com", rejected for the added "dot").
            '.' if k > 0 && chars[k - 1].is_alphanumeric() && domain(&chars[k + 1..]) => text.push_str(" dot "),
            // So is a dot inside any written name, two letters or more after it (voice-drop sweep 14 Nov 15:22: "T3.codes"
            // heard "T3 dot codes", rejected twice for the added "dot"). One letter after it is an abbreviation ("a.m.",
            // "e.g.", "U.S."), said without the dot.
            '.' if k > 0 && chars[k - 1].is_alphanumeric() && named_after_dot(&chars[k + 1..]) => text.push_str(" dot "),
            // A dot that starts a word is the spoken "dot" of an address (".ai"), which the recognizer writes bare.
            '.' if chars.get(k + 1).is_some_and(|c| c.is_alphabetic()) && (k == 0 || chars[k - 1].is_whitespace()) => {
                text.push_str(" dot ")
            }
            // Said as words (`drama3::spell_symbols`), however the recognizer writes them.
            '&' => text.push_str(" and "),
            '+' => text.push_str(" plus "),
            '@' => text.push_str(" at "),
            '°' => text.push_str(" degrees "),
            '×' => text.push_str(" x "),
            // "1920x1080" is the two numbers apart, on both sides.
            'x' if k > 0 && chars[k - 1].is_ascii_digit() && chars.get(k + 1).is_some_and(char::is_ascii_digit) => text.push_str(" x "),
            '#' if chars.get(k + 1).is_some_and(char::is_ascii_digit) => text.push_str(" number "),
            // A dash between numbers ("4-1", "9–5") is a range or score: `RANGE`, never joined across.
            '-' | '–' | '—' if k > 0 && chars[k - 1].is_ascii_digit() && chars.get(k + 1).is_some_and(char::is_ascii_digit) => {
                text.push_str(" ~ ")
            }
            '’' => text.push('\''),
            c if c.is_alphanumeric() || c == '\'' => text.push(c),
            _ => text.push(' '),
        }
    }
    let mut tokens = Vec::new();
    for token in text.split_whitespace().map(|w| w.trim_matches('\'')).filter(|w| !w.is_empty()) {
        // A number's "'s" is said after the number, however it is written (bug note 2026-11-17T14-48-55: "version
        // seven's measured numbers" heard "version 7's" on all three takes, and the sentence went to the lighter voice):
        // the number and its "'s" apart, on both sides.
        if let Some(stem) = token.strip_suffix("'s").filter(|s| {
            let written_ordinal = ["st", "nd", "rd", "th"].iter().any(|e| s.strip_suffix(e).is_some_and(digits));
            digits(s) || written_ordinal || number(s).is_some() || ordinal(s).is_some()
        }) {
            tokens.extend([stem, "'s"]);
            continue;
        }
        // The mirror (voice-drop sweep 19 Nov, W2): since the rule above, "the long one's builder" is "1 's" here while
        // the heard "Long Ones" stayed one token (18 Nov 20:31 and 21:06, all three takes each, lighter voice). A number
        // word or digits with a plural "s" ("ones", "sevens", "7s") is the number and its "s" apart, on both sides. A
        // tens number is left whole: "80s" and "eighties" are a decade (`decade`).
        if let Some(stem) = token.strip_suffix('s').filter(|s| {
            const ENGLISH: [&str; 18] = ["one", "two", "three", "four", "five", "seven", "eight", "nine", "eleven", "twelve",
                "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen", "six"];
            (digits(s) && !s.ends_with('0')) || ENGLISH.contains(s)
        }) {
            tokens.extend([stem, "'s"]);
            continue;
        }
        match suffixed(token) {
            Some((n, suffix)) => tokens.extend([n, suffix]),
            None => tokens.push(token),
        }
    }
    // "7 p.m." is the hour's "pm" too (W3).
    let mut k = 1;
    while k + 1 < tokens.len() {
        if digits(tokens[k - 1]) && tokens[k - 1].len() <= 2 && matches!(tokens[k], "a" | "p") && tokens[k + 1] == "m" {
            let merged = if tokens[k] == "a" { "am" } else { "pm" };
            tokens.splice(k..k + 2, [merged]);
        }
        k += 1;
    }
    let mut result: Vec<String> = Vec::new();
    // A number at `at`, spelled or in digits, with a following thousand ("20 thousand", "20k").
    let amount = |at: usize| -> Option<(u64, usize)> {
        if let Some(found) = spelled(&tokens[at..]) {
            return Some(found);
        }
        // A leading zero is part of what was said ("00 40" for a time, heard "0040"; 24 Oct 01:16): such a token stays
        // as written, on both sides.
        if tokens[at].len() > 1 && tokens[at].starts_with('0') {
            return None;
        }
        let n: u64 = tokens[at].parse().ok().filter(|_| digits(tokens[at]))?;
        match tokens.get(at + 1) {
            Some(w) if thousand(w) || *w == "k" => Some((n.saturating_mul(1000), 2)),
            _ => Some((n, 1)),
        }
    };
    let mut i = 0;
    while i < tokens.len() {
        let after_number = result.last().is_some_and(|w| digits(w));
        // An abbreviated unit after a spelled magnitude: "2 mln zł" is "2 million złoty".
        let after_amount = after_number || result.last().is_some_and(|w| matches!(w.as_str(), "million" | "billion"));
        if tokens[i] == "." {
            // Spoken as "point", which is dropped between numbers too: both are "5 5".
            i += 1;
        } else if let Some((n, used)) = amount(i) {
            result.push(n.to_string());
            i += used;
        } else if tokens[i] == "point" && after_number && i + 1 < tokens.len() && amount(i + 1).is_some() {
            // "five point five" is "5.5", whose point the punctuation pass drops.
            i += 1;
        } else if after_number
            && tokens[i] == "and"
            && amount(i + 1).is_some_and(|(_, used)| tokens.get(i + 1 + used).is_some_and(|w| fraction(w)))
        {
            // The "and" of a mixed number is not written: "three and three quarter hours" heard "3 3 quarter hours" (2 Nov
            // 23:47, all three takes rejected and the sentence went to the lighter voice).
            i += 1;
        } else if after_number && tokens[i] == "and" && tokens.get(i + 1) == Some(&"a") && tokens.get(i + 2) == Some(&"half") {
            if tokens.get(i + 3).is_some_and(|w| thousand(w)) {
                // "two and a half thousand" is 2500, which the recognizer writes "2,500" or "2.500" (25-26 Oct: six
                // takes rejected as "2 5 1000").
                let n: u64 = result.last().and_then(|w| w.parse().ok()).unwrap_or(0);
                *result.last_mut().unwrap() = n.saturating_mul(1000).saturating_add(500).to_string();
                i += 4;
            } else {
                // "three and a half" is 3.5, which the recognizer writes "3.5".
                result.push("5".to_owned());
                i += 3;
            }
        } else if let (Some(currency), Some((n, used))) = (
            matches!(tokens[i], "$" | "€" | "£").then(|| unit(tokens[i], false)).flatten(),
            (i + 1 < tokens.len()).then(|| amount(i + 1)).flatten(),
        ) {
            // "$20" is said "20 dollars", "$1.5 billion" "1.5 billion dollars".
            result.push(n.to_string());
            i += 1 + used;
            while i < tokens.len() {
                if matches!(tokens[i], "." | "point") && tokens.get(i + 1).is_some_and(|w| digits(w)) {
                    result.push(tokens[i + 1].to_owned());
                    i += 2;
                } else if let Some(magnitude) = unit(tokens[i], true).filter(|u| matches!(*u, "million" | "billion")) {
                    result.push(magnitude.to_owned());
                    i += 1;
                } else if tokens[i] == "m" {
                    result.push("million".to_owned());
                    i += 1;
                } else {
                    break;
                }
            }
            result.push(currency.to_owned());
        } else if let Some((n, suffix)) = ordinal(tokens[i]) {
            // An ordinal as the recognizer writes it ("twentieth" is "20th", "twenty first" "21st"; 24 Oct 03:03: all
            // three takes of "the twentieth century" heard "20th" and the sentence went to the lighter voice).
            match result.last().and_then(|w| w.parse::<u32>().ok()).filter(|t| after_number && n < 10 && (20..100).contains(t) && t % 10 == 0) {
                Some(tens) => *result.last_mut().unwrap() = format!("{}{}", tens + n, suffix),
                None => result.push(format!("{n}{suffix}")),
            }
            i += 1;
        } else if after_number && matches!(tokens[i], "x" | "na" | "razy") {
            // "1920x1080" is said "1920 by 1080", "4x faster" "4 times faster".
            let between = tokens.get(i + 1).is_some_and(|w| w.starts_with(|c: char| c.is_ascii_digit()) || spelled(&tokens[i + 1..]).is_some());
            // Polish "2 na 3", "4 razy".
            let by = match tokens[i] { "na" => true, "razy" => false, _ => between };
            result.push(if by { "by" } else { "times" }.to_owned());
            i += 1;
        } else if result.last().is_some_and(|w| w == "degrees") && matches!(tokens[i], "c" | "f") {
            result.push(if tokens[i] == "c" { "celsius" } else { "fahrenheit" }.to_owned());
            i += 1;
        } else if let Some(word) = unit(tokens[i], after_amount) {
            result.push(word.to_owned());
            i += 1;
        } else {
            match tokens[i] {
                "don't" => result.extend(["do".into(), "not".into()]),
                "can't" | "cannot" => result.extend(["can".into(), "not".into()]),
                "won't" => result.extend(["will".into(), "not".into()]),
                word => result.push(decade(word).unwrap_or_else(|| word.to_owned())),
            }
            i += 1;
        }
    }
    // "four to one" is written "4-1" (a score or a range): the "to" between two numbers is `RANGE` on both sides (26 Oct:
    // three takes of "four to one" rejected for "-to"). It stays a token, so "4 to 1" heard "41" is no joined number.
    // A unit or scale said once for a range is written after both numbers: "a hundred to three hundred dollars" heard
    // "$100 to $300", "19 to 42 million" heard "19 million to 42 million" (4 Nov 02:15 and 02:29: every take rejected for
    // "+to" and the sentence went to the lighter voice). The run after the first number is dropped on both sides.
    let shared = |w: &str| matches!(w, "dollar" | "euro" | "pound" | "złoty" | "percent" | "million" | "billion" | "gigabyte" | "terabyte" | "megabyte" | "kilobyte" | "millisecond" | "hertz" | "decibel");
    let mut k = 1;
    while k < result.len() {
        let run = result[k..].iter().take_while(|w| shared(w)).count();
        let to = k + run;
        if run > 0
            && digits(&result[k - 1])
            && result.get(to).is_some_and(|w| w == "to")
            && result.get(to + 1).is_some_and(|w| digits(w))
            && result.get(to + 2..to + 2 + run).is_some_and(|r| r == &result[k..to])
        {
            result.drain(k..to);
        }
        k += 1;
    }
    // An ordinal after the "to" counts as its number: "twenty to thirty second" is "20 to 32nd" here, and the recognizer
    // writes "20 to 30 seconds" (`seconds_or_ordinal`; 13 Nov 13:34).
    let numeric = |w: &str| digits(w) || ["st", "nd", "rd", "th"].iter().any(|s| w.strip_suffix(s).is_some_and(|n| !n.is_empty() && digits(n)));
    for k in 1..result.len().saturating_sub(1) {
        if result[k] == "to" && digits(&result[k - 1]) && numeric(&result[k + 1]) {
            result[k] = RANGE.to_owned();
        }
    }
    // A thousand said once for a range ("19 to 42 thousand dollars", heard "$19,000 to $42,000"; 2 Nov 15:58, three
    // takes): the first number is in thousands too, on both sides.
    for k in 1..result.len().saturating_sub(1) {
        if result[k] == RANGE {
            if let (Ok(a), Ok(b)) = (result[k - 1].parse::<u64>(), result[k + 1].parse::<u64>()) {
                if (1..1000).contains(&a) && b >= 1000 && b % 1000 == 0 && a * 1000 <= b && b < a * 10_000 {
                    result[k - 1] = (a * 1000).to_string();
                }
            }
        }
    }
    // The spoken form says "32 dollars and 58 cents", and the recognizer writes "$32.58", here "32 58 dollar" (voice-drop
    // sweep 19 Nov, W7: 18 Nov 23:46, all three takes, lighter voice). An amount with its cents, "and" or not, is the
    // amount, its cents in two digits and its unit, on both sides.
    let cents = |unit: &str, w: &str| match unit {
        "dollar" | "euro" => matches!(w, "cent" | "cents"),
        "pound" => matches!(w, "p" | "pence" | "penny"),
        "złoty" => matches!(w, "grosz" | "grosze" | "groszy"),
        _ => false,
    };
    let mut k = 0;
    while k + 3 < result.len() {
        let and = usize::from(result[k + 2] == "and");
        let at = k + 2 + and;
        if digits(&result[k])
            && matches!(result[k + 1].as_str(), "dollar" | "euro" | "pound" | "złoty")
            && result.get(at).is_some_and(|w| digits(w) && w.len() <= 2)
            && result.get(at + 1).is_some_and(|w| cents(&result[k + 1], w))
        {
            let unit = result[k + 1].clone();
            let small = format!("{:0>2}", result[at]);
            result.splice(k + 1..at + 2, [small, unit]);
        }
        k += 1;
    }
    // "one dollar thirty six" is written "$1.36", whose cents come before the unit.
    let mut k = 0;
    while k + 2 < result.len() {
        if digits(&result[k]) && result[k + 1] == "dollar" && digits(&result[k + 2]) && result[k + 2].len() <= 2 {
            result.swap(k + 1, k + 2);
        }
        k += 1;
    }
    month_days(&mut result);
    result
}
fn month(word: &str) -> bool {
    matches!(word, "january" | "february" | "march" | "april" | "may" | "june" | "july" | "august" | "september"
        | "october" | "november" | "december")
}
/// A day of the month is said as an ordinal or not, however it is written ("1 December" said "the first of December",
/// "November 1st" heard "November 1"; 8 Nov 06:00 and 9 Nov 13:05: every take rejected and the sentence went to the
/// lighter voice). Next to a month name, a day's ordinal ending and an "of" before the month drop on both sides. The
/// day itself is still compared as a number.
fn month_days(result: &mut Vec<String>) {
    let day = |w: &str| -> Option<String> {
        let n = ["st", "nd", "rd", "th"].iter().find_map(|e| w.strip_suffix(e)).unwrap_or(w);
        (digits(n) && n.parse::<u32>().is_ok_and(|d| (1..=31).contains(&d))).then(|| n.to_owned())
    };
    let mut k = 0;
    while k < result.len() {
        if let Some(n) = day(&result[k]) {
            let of_month = result.get(k + 1).is_some_and(|w| w == "of") && result.get(k + 2).is_some_and(|w| month(w));
            let next_to_month = result.get(k + 1).is_some_and(|w| month(w)) || (k > 0 && month(&result[k - 1]));
            if of_month || next_to_month {
                result[k] = n;
                if of_month {
                    result.remove(k + 1);
                }
            }
        }
        k += 1;
    }
}
/// The fraction of a mixed number ("three and three quarters").
fn fraction(word: &str) -> bool {
    matches!(word, "quarter" | "quarters" | "third" | "thirds" | "half" | "halves" | "fifths" | "eighths" | "3rd" | "5th" | "8th")
}
/// A decade as the recognizer writes it: "forties" is "40s", and so is "40's" (3 Nov 19:10: "mid-forties" heard "mid
/// 40s" on all three takes, and the sentence went to the lighter voice).
fn decade(word: &str) -> Option<String> {
    const TENS: [&str; 8] = ["twenties", "thirties", "forties", "fifties", "sixties", "seventies", "eighties", "nineties"];
    if let Some(k) = TENS.iter().position(|t| *t == word) {
        return Some(format!("{}0s", k + 2));
    }
    let n = word.strip_suffix("'s")?;
    (digits(n) && n.ends_with('0')).then(|| format!("{n}s"))
}
/// The token for a "to" or dash between two numbers (`words`): free to drop on either side ("4 to 1" heard "4 1"), but
/// a compound never joins across it ("4 to 1" heard "41", "9 to 5" heard "95": another number; review, night 1027).
const RANGE: &str = "~";
fn protected(word: &str) -> bool {
    matches!(
        word,
        "not"
            | "no"
            | "never"
            | "nie"
            | "nigdy"
            | "hundred"
            | "thousand"
            | "million"
            | "billion"
            | "sto"
            | "tysiąc"
            | "tysiące"
            | "milion"
            | "first"
            | "second"
            | "third"
            | "fourth"
            | "fifth"
            | "sixth"
            | "seventh"
            | "eighth"
            | "ninth"
            | "tenth"
            | "eleventh"
            | "twelfth"
            | "thirteenth"
            | "fourteenth"
            | "fifteenth"
            | "sixteenth"
            | "seventeenth"
            | "eighteenth"
            | "nineteenth"
            | "twentieth"
            | "thirtieth"
            | "fortieth"
            | "fiftieth"
            | "sixtieth"
            | "seventieth"
            | "eightieth"
            | "ninetieth"
            | "pierwszy"
            | "drugi"
            | "trzeci"
            | "czwarty"
            | "piąty"
            | "szósty"
            | "siódmy"
            | "ósmy"
            | "dziewiąty"
            | "dziesiąty"
            | "dwieście"
            | "trzysta"
            | "czterysta"
            | "pięćset"
            | "sześćset"
            | "siedemset"
            | "osiemset"
            | "dziewięćset"
            // Units and currencies (`unit`): "20 dollars" is not "20 euros", and a dropped unit changes the amount.
            | "dollar"
            | "euro"
            | "pound"
            | "percent"
            | "złoty"
            | "gigabyte"
            | "terabyte"
            | "megabyte"
            | "kilobyte"
            | "millisecond"
            | "degrees"
            | "celsius"
            | "fahrenheit"
            | "kilometre"
            | "metre"
            | "centimetre"
            | "millimetre"
            | "kilogram"
            | "hertz"
            | "decibel"
    ) || word.ends_with("n't")
        || word.chars().any(char::is_numeric)
}
fn noise(word: &str) -> bool {
    matches!(
        word,
        "a" | "an" | "the" | "uh" | "um" | "erm" | "hmm" | "yyy" | "eee"
    )
}
fn repeated_run(expected: &[String], actual: &[String]) -> bool {
    use std::collections::HashMap;
    // Every newly repeated phrase is checked, including non-adjacent repetitions.
    for width in 2..=actual.len() / 2 {
        let mut counts = HashMap::new();
        for run in actual.windows(width) {
            *counts.entry(run).or_insert(0usize) += 1;
        }
        for (run, count) in counts {
            if count >= 2
                && count
                    > expected
                        .windows(width)
                        .filter(|candidate| *candidate == run)
                        .count()
            {
                return true;
            }
        }
    }
    false
}
/// The value of a Roman numeral the recognizer may write for a spoken number ("Opus five" heard as "Opus V").
fn roman(word: &str) -> Option<u32> {
    if word.is_empty() || word.len() > 8 || !word.chars().all(|c| "ivxlc".contains(c)) {
        return None;
    }
    let value = |c| match c { 'i' => 1, 'v' => 5, 'x' => 10, 'l' => 50, _ => 100 };
    let digits: Vec<u32> = word.chars().map(value).collect();
    let total = digits.iter().enumerate().map(|(k, d)| {
        if digits.get(k + 1).is_some_and(|next| next > d) { -(*d as i64) } else { *d as i64 }
    }).sum::<i64>();
    // Only the canonical spelling counts ("iv", never "iiii" or "vx").
    let canonical = |mut n: u32| {
        let mut out = String::new();
        for (v, s) in [(100, "c"), (90, "xc"), (50, "l"), (40, "xl"), (10, "x"), (9, "ix"), (5, "v"), (4, "iv"), (1, "i")] {
            while n >= v { out.push_str(s); n -= v; }
        }
        out
    };
    (1..=100).contains(&total).then_some(total as u32).filter(|n| canonical(*n) == word)
}
/// The words a lone "m" after a number stands for: the recognizer writes "600m" for "600 million", and "m" is also
/// the usual abbreviation of these.
fn m(word: &str) -> bool {
    matches!(word, "million" | "meter" | "meters" | "metre" | "metres" | "minute" | "minutes" | "mile" | "miles")
}
/// One spoken word written two ways: the same token, a numeral and its Roman form, or "m" and a word it abbreviates.
fn same(expected: &str, actual: &str) -> bool {
    expected == actual
        || (expected == "m" && m(actual))
        || (actual == "m" && m(expected))
        || matches!((expected.parse::<u32>().ok(), roman(actual)), (Some(x), Some(y)) if x == y)
        || matches!((roman(expected), actual.parse::<u32>().ok()), (Some(x), Some(y)) if x == y)
}
/// The recognizer's spelling of the same spoken word: an inflection or a dropped or doubled letter at the word's end
/// ("processes" heard as "processors", "Heimdall" as "Heimdal", "notices" as "notice"). Never a protected word, a
/// short word or a different stem; as the final word it may not be shorter (a cut tail is what the check catches).
fn near(expected: &str, actual: &str) -> bool {
    if protected(expected) || protected(actual) {
        return false;
    }
    let (a, b): (Vec<char>, Vec<char>) = (expected.chars().collect(), actual.chars().collect());
    if a.len() < 5 || b.len() < 5 {
        return false;
    }
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    if prefix < 4 || prefix + 3 < a.len().max(b.len()) {
        return false;
    }
    // Edit distance of the differing tails (at most three characters each).
    let (x, y) = (&a[prefix..], &b[prefix..]);
    let mut row: Vec<usize> = (0..=y.len()).collect();
    for (i, cx) in x.iter().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, cy) in y.iter().enumerate() {
            let next = (previous + usize::from(cx != cy)).min(row[j] + 1).min(row[j + 1] + 1);
            previous = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[y.len()] <= 2
}
/// How an English word sounds, as far as its spelling shows: the consonants by sound ("c" before e/i/y is "s", "x" is
/// "ks", "ch"/"sh" one sound, "ph" is "f", a silent final "e" or "gh" dropped, doubled letters once) and the vowels,
/// the first exactly and later (unstressed) ones as one vowel. `None` for a word that is protected, short or not
/// plain letters: those are never compared by sound.
fn sound(word: &str) -> Option<String> {
    let word: String = word.chars().filter(|c| *c != '\'').collect();
    if protected(&word) || word.chars().count() < 3 || !word.chars().all(|c| c.is_ascii_lowercase()) {
        return None;
    }
    let vowel = |c: u8| b"aeiouy".contains(&c);
    // A doubled consonant is one sound, "xx" too ("benchmaxxing"/"benchmaxing", 20 Oct).
    let mut s = word.into_bytes();
    s.dedup_by(|next, previous| next == previous && !vowel(*next));
    // A silent final "e" after a consonant is dropped once the consonant's sound is known ("licence": the "c" before
    // it is still an "s", 20 Oct "licence"/"license").
    let silent_e = s.len() > 3 && s.ends_with(b"e") && !vowel(s[s.len() - 2]);
    let mut out = Vec::new();
    let mut k = 0;
    while k < s.len() {
        let next = s.get(k + 1).copied();
        let (code, used): (&[u8], usize) = match (s[k], next) {
            (b't', Some(b'c')) if s.get(k + 2) == Some(&b'h') => (b"X", 3),
            (b'c' | b's', Some(b'h')) => (b"X", 2),
            (b'p', Some(b'h')) => (b"f", 2),
            (b'g', Some(b'h')) if k > 0 => (b"", 2),
            (b'w', Some(b'h')) => (b"w", 2),
            (b'w', Some(b'r')) | (b'k', Some(b'n')) if k == 0 => (b"", 1),
            // A leading "x" before a consonant is the letter's name: "XLlama" is said "ex-llama" as "ExLlama" is
            // (night 10–11 Nov sweep, row 13: "ExLlamaV3" heard "XLama V3" on all three takes).
            (b'x', Some(c)) if k == 0 && !vowel(c) => (b"eks", 1),
            // So are "m", "l", "n" and "f" before a consonant (voice-drop sweep 19 Nov, W4: "Emfire" heard "Mfire",
            // "MFire" and "M Fire", 14 takes rejected over 17–19 Nov and one sentence to the lighter voice). No English
            // word starts so; "s" is left out, as "stop" is no "estop".
            // "Mc" is a name's "Mac" ("McLeod"), never "em".
            (b'm', Some(c)) if k == 0 && !vowel(c) && c != b'c' => (b"em", 1),
            (b'l', Some(c)) if k == 0 && !vowel(c) => (b"el", 1),
            (b'n', Some(c)) if k == 0 && !vowel(c) => (b"en", 1),
            (b'f', Some(c)) if k == 0 && !vowel(c) && c != b'r' && c != b'l' => (b"ef", 1),
            (b'c', Some(b'k')) => (b"k", 2),
            (b'q', Some(b'u')) => (b"kw", 2),
            (b'q', _) => (b"k", 1),
            (b'x', _) => (b"ks", 1),
            (b'z', _) => (b"s", 1),
            (b'c', Some(b'e' | b'i' | b'y')) => (b"s", 1),
            (b'c', _) => (b"k", 1),
            _ => (std::slice::from_ref(&s[k]), 1),
        };
        for &c in code {
            if out.last() != Some(&c) {
                out.push(c);
            }
        }
        k += used;
    }
    if silent_e && out.last() == Some(&b'e') {
        out.pop();
    }
    // A final "r" after an unstressed later vowel is not said in Jarvis's British speech: "adder" sounds as "add a"
    // (2 Nov 05:49: "the add a model kit" heard "the Adder model kit" on all three takes).
    let groups = out.iter().enumerate().filter(|&(k, c)| vowel(*c) && !(k == 0 && *c == b'y') && (k == 0 || !vowel(out[k - 1]))).count();
    if out.len() >= 3 && out.last() == Some(&b'r') && vowel(out[out.len() - 2]) && groups >= 2 {
        out.pop();
    }
    // The first vowel group as written; every later one is a single unstressed vowel.
    let mut key = String::new();
    let mut seen_vowel = false;
    let mut k = 0;
    while k < out.len() {
        if vowel(out[k]) && !(k == 0 && out[k] == b'y') {
            let start = k;
            while k < out.len() && vowel(out[k]) {
                k += 1;
            }
            if seen_vowel {
                key.push('a');
            } else {
                key.push_str(std::str::from_utf8(&out[start..k]).ok()?);
            }
            seen_vowel = true;
        } else {
            key.push(out[k] as char);
            k += 1;
        }
    }
    Some(key)
}
/// Two spellings of the same sound ("cache"/"cash", "Mac's"/"max", "Vercel"/"versal"): the recognizer cannot tell
/// them apart, so the take said the word (19 Oct: each rejected all three correct Jarvis takes of a sentence).
fn sounds_alike(expected: &str, actual: &str) -> bool {
    expected != actual && matches!((sound(expected), sound(actual)), (Some(x), Some(y)) if x == y)
}
/// The sounds of a word in a rough common spelling, for comparing a foreign name with the English recognizer's
/// spelling of it: Polish letters by their sound ("ś"/"sz"/"sch"/"sh" one sound, "w" and "v" one sound, "ł" a "w",
/// "cz"/"ć"/"ch" one sound in English), other accents dropped, each vowel group one mark, doubled sounds once.
fn rough(word: &str) -> String {
    let polish = word.chars().any(|c| "ąćęłńóśźż".contains(c));
    let s: Vec<char> = word.chars().filter(|c| *c != '\'').collect();
    let mut out: Vec<char> = Vec::new();
    let mut k = 0;
    while k < s.len() {
        let next = s.get(k + 1).copied();
        let (code, used): (&str, usize) = match (s[k], next) {
            ('s', Some('c')) if s.get(k + 2) == Some(&'h') => ("X", 3),
            ('s', Some('h' | 'z')) | ('ś', _) => ("X", if s[k] == 'ś' { 1 } else { 2 }),
            ('t', Some('c')) if s.get(k + 2) == Some(&'h') => ("C", 3),
            ('c', Some('h')) if polish => ("h", 2),
            ('c', Some('h' | 'z')) | ('ć', _) => ("C", if s[k] == 'ć' { 1 } else { 2 }),
            ('r', Some('z')) if polish => ("Z", 2),
            ('ż' | 'ź', _) => ("Z", 1),
            ('z', Some('h')) => ("Z", 2),
            ('p', Some('h')) => ("f", 2),
            ('c', Some('k')) => ("k", 2),
            ('c', Some('e' | 'i' | 'y')) if !polish => ("s", 1),
            ('c', _) if polish => ("ts", 1),
            ('c' | 'q', _) => ("k", 1),
            ('x', _) => ("ks", 1),
            ('w', _) if !polish && next.is_none_or(|c| !"aeiouy".contains(c)) => ("", 1),
            ('w' | 'v', _) => ("v", 1),
            ('ł', _) => ("w", 1),
            ('j', _) if polish => ("y", 1),
            ('ą', _) => ("on", 1),
            ('ę', _) => ("en", 1),
            ('ó', _) => ("u", 1),
            ('ń', _) => ("n", 1),
            (c, _) => {
                let plain: String = c.to_string().nfkd().filter(char::is_ascii_alphanumeric).collect();
                k += 1;
                for c in plain.chars() {
                    let c = if "aeiouy".contains(c) { 'a' } else { c };
                    if out.last() != Some(&c) {
                        out.push(c);
                    }
                }
                continue;
            }
        };
        for c in code.chars() {
            let c = if "aeiouy".contains(c) { 'a' } else { c };
            if out.last() != Some(&c) {
                out.push(c);
            }
        }
        k += used;
    }
    out.into_iter().collect()
}
/// A foreign name heard by the English recognizer in its own spelling ("Światowid" as "Schwiatovid", 20 Oct: all
/// three correct takes rejected): the expected word has letters outside English, the heard one is plain letters, and
/// their rough sounds (`rough`, five or more) are at most one sound apart. Never a protected word.
fn foreign_alike(expected: &str, actual: &str) -> bool {
    if expected.is_ascii() || !actual.chars().all(|c| c.is_ascii_lowercase()) || protected(actual) {
        return false;
    }
    let (x, y): (Vec<char>, Vec<char>) = (rough(expected).chars().collect(), rough(actual).chars().collect());
    if x.len() < 5 || y.len() < 5 {
        return false;
    }
    let mut row: Vec<usize> = (0..=y.len()).collect();
    for (i, cx) in x.iter().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, cy) in y.iter().enumerate() {
            let next = (previous + usize::from(cx != cy)).min(row[j] + 1).min(row[j + 1] + 1);
            previous = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[y.len()] <= 1
}
/// `parts` (two to `MAX_PARTS` words) heard as the single word `whole`, or the reverse: a compound written as one word
/// or several ("pull down"/"pulldown", "13 51"/"1351", "OneForAll"/"one for all", "DFlash2"/"D Flash 2"). Number words
/// were turned into digits by `words`, so a digit part is also tried spelled out ("every one" is "every 1" here).
/// Without a number or negation, the joined spelling may also sound alike ("a Vercel" heard as "Aversel").
fn joined(parts: &[String], whole: &str) -> bool {
    fn spelled(word: &str) -> &str {
        const WORDS: [&str; 13] = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven", "twelve"];
        word.parse::<usize>().ok().and_then(|n| WORDS.get(n)).copied().unwrap_or(word)
    }
    fn concatenates(parts: &[String], rest: &str) -> bool {
        match parts.split_first() {
            None => rest.is_empty(),
            // A letter "o" said as zero ("GPT-4o" heard "GPT-4.0", 26 Oct, three takes).
            // "too" said after a number is heard as its digit ("aimed at 8.5 too" heard "8.52", 3 Nov 03:51, three takes).
            // Night 12–13 Nov: "GPT 4o's" heard "GPT-4.0's" (12 Nov 09:23, all three takes): the zero keeps its "'s".
            // A magnitude after a number is written as its letter: "VL 32B" heard "VL32B" (09:31, all three takes).
            Some((first, more)) => {
                // (`decade` writes the heard "0's" as "0s".)
                let zero = match first.as_str() { "0" => Some("o"), "0's" | "0s" => Some("o's"), _ => None };
                let letter = match first.as_str() { "billion" => "b", "million" => "m", _ => first.as_str() };
                // Night 13–14 Nov sweep: an ordinal `words` wrote in digits is also its word, so "Second hand" ("2nd
                // hand") heard "Secondhand" is the compound (13 Nov 10:09, all three takes, lighter voice).
                let ordinal = ordinal_word(first).unwrap_or(first.as_str());
                [first.as_str(), spelled(first), zero.unwrap_or(first.as_str()), if first == "too" { "2" } else { first.as_str() }, letter, ordinal]
                    .iter()
                    .any(|form| rest.strip_prefix(*form).is_some_and(|tail| concatenates(more, tail)))
            }
        }
    }
    if !(2..=MAX_PARTS).contains(&parts.len()) {
        return false;
    }
    if seconds_or_ordinal(parts, whole) {
        return true;
    }
    if contraction(whole).is_some_and(|(stem, clitic)| parts[0] == stem && clitic_words(clitic).contains(&parts[1].as_str())) {
        return true;
    }
    // A first word said as a letter's name and written as the letter, joined to the rest: "queue time" heard "QTime"
    // (night 10–11 Nov sweep, row 11: all three takes, and the sentence went to the lighter voice).
    if letter_name(&parts[0]).is_some_and(|letter| whole.strip_prefix(letter).is_some_and(|rest| !rest.is_empty() && concatenates(&parts[1..], rest))) {
        return true;
    }
    concatenates(parts, whole)
        || (!protected(whole) && !parts.iter().any(|p| protected(p)) && sounds_alike(&parts.concat(), whole))
        || compound_alike(&parts.concat(), whole)
}
/// Written words the recognizer joined into one heard word (`glued`, `letters_and`). One way only: a written
/// "workers" heard "work is" is a changed word.
fn heard_joined(written: &[String], heard: &str) -> bool {
    glued(written, heard) || letters_and(written, heard)
}
/// Two written words heard as one (voice-drop sweep 19 Nov, W1): an unstressed "is", "as" or "us" glued onto the word
/// before it as "-ers" ("point is" heard "pointers", 15 Nov 15:58; "mark as" heard "markers", 16 Nov 15:43; "island as"
/// heard "islanders" and "islander's", 17 Nov 12:48; all three takes each, lighter voice), "a" as "-er" or "-a", and a
/// word said as a letter's name written as the letter on the next word ("you public" heard "UPublic", 18 Nov 18:00).
/// The first word has three letters or more; no number, negation or unit takes part.
fn glued(parts: &[String], whole: &str) -> bool {
    let [first, second] = parts else { return false };
    if [first.as_str(), second.as_str(), whole].iter().any(|w| protected(w)) || !first.chars().all(|c| c.is_alphabetic()) {
        return false;
    }
    let reduced: &[&str] = match second.as_str() {
        "is" | "as" | "us" => &["ers", "er's"],
        "a" => &["er", "a"],
        _ => &[],
    };
    if first.chars().count() >= 3 && whole.strip_prefix(first.as_str()).is_some_and(|rest| reduced.contains(&rest)) {
        return true;
    }
    let letter = match first.as_str() { "you" => "u", "are" => "r", "see" => "c", "why" => "y", "oh" => "o", "be" => "b", _ => return false };
    second.chars().count() >= 3 && second.chars().all(|c| c.is_alphabetic()) && whole.strip_prefix(letter) == Some(second.as_str())
}
/// Single letters joined by "and" heard as the letters (voice-drop sweep 19 Nov, W6: "R and D" heard "RD" on all three
/// takes, 17 Nov 13:22, lighter voice). `words` writes "R&D" as "r and d" already.
fn letters_and(parts: &[String], whole: &str) -> bool {
    let [left, and, right] = parts else { return false };
    let letter = |w: &str| w.chars().count() == 1 && w.chars().all(|c| c.is_alphabetic());
    and == "and" && letter(left) && letter(right) && whole == format!("{left}{right}")
}
/// The ordinal word of a token `words` wrote in digits ("2nd" is "second"), for the ordinals `ordinal` reads.
fn ordinal_word(token: &str) -> Option<&'static str> {
    const ORDINALS: [&str; 27] = ["first", "second", "third", "fourth", "fifth", "sixth", "seventh", "eighth", "ninth",
        "tenth", "eleventh", "twelfth", "thirteenth", "fourteenth", "fifteenth", "sixteenth", "seventeenth",
        "eighteenth", "nineteenth", "twentieth", "thirtieth", "fortieth", "fiftieth", "sixtieth", "seventieth",
        "eightieth", "ninetieth"];
    ORDINALS.iter().copied().find(|w| ordinal(w).is_some_and(|(n, suffix)| token == format!("{n}{suffix}")))
}
/// "thirty second" is a duration as well as an ordinal: `words` writes the said "a thirty second clip" as "32nd", and
/// the recognizer as "30 seconds" (13 Nov 13:34: "a twenty to thirty second screen clip", all three takes, lighter
/// voice). A tens number with "second" or "seconds" is the ordinal two past it; the same speech, but for an "s".
fn seconds_or_ordinal(parts: &[String], whole: &str) -> bool {
    let [tens, second] = parts else { return false };
    let Some(n) = whole.strip_suffix("nd").and_then(|n| n.parse::<u32>().ok()) else { return false };
    matches!(second.as_str(), "second" | "seconds")
        && tens.parse::<u32>().is_ok_and(|t| digits(tens) && (20..100).contains(&t) && t % 10 == 0 && n == t + 2)
}
/// The letter a word is the spoken name of, for the letters whose names are not everyday words ("queue" is "q", "ex"
/// is "x"). "are", "you", "see", "why", "oh" and "be" are left out: those words are said for themselves.
fn letter_name(word: &str) -> Option<&'static str> {
    Some(match word {
        "queue" | "cue" => "q",
        "ex" => "x",
        "jay" => "j",
        "kay" => "k",
        "gee" => "g",
        "tee" => "t",
        "pee" => "p",
        "vee" => "v",
        "zed" | "zee" => "z",
        "dee" => "d",
        "el" => "l",
        "em" => "m",
        "es" => "s",
        "ef" => "f",
        "aitch" => "h",
        "bee" => "b",
        _ => return None,
    })
}
/// A letter written alone heard as its spoken name, every letter whose name is a word of its own ("c" heard "see",
/// voice-drop sweep 14 Nov 15:18: two takes rejected before the third was kept). One way only: a written "see" is the
/// word, and `letter_name` keeps it out.
fn lone_letter_said(letter: &str, heard: &str) -> bool {
    let names: &[&str] = match letter {
        "a" => &["ay"],
        "b" => &["be", "bee"],
        "c" => &["see", "sea", "cee"],
        "d" => &["dee"],
        "e" => &["ee"],
        "f" => &["ef", "eff"],
        "g" => &["gee"],
        "h" => &["aitch", "haitch"],
        "i" => &["eye", "aye"],
        "j" => &["jay"],
        "k" => &["kay"],
        "l" => &["el", "ell"],
        "m" => &["em"],
        "n" => &["en"],
        "o" => &["oh", "owe"],
        "p" => &["pee", "pea"],
        "q" => &["queue", "cue"],
        "r" => &["are", "ar"],
        "s" => &["es", "ess"],
        "t" => &["tee", "tea"],
        "u" => &["you"],
        "v" => &["vee"],
        "x" => &["ex"],
        "y" => &["why"],
        "z" => &["zed", "zee"],
        _ => return false,
    };
    names.contains(&heard)
}
/// A name of letters and digits heard in another spelling of its letters, the digits exactly the same: "DINOv3" heard
/// "Dyno V3" (2 Nov, five sentences, three of them sent to the lighter voice). The letter runs sound alike (a "y" as
/// a vowel is an "i"), the digit runs are equal and in the same places.
fn compound_alike(expected: &str, actual: &str) -> bool {
    let shape = |w: &str| -> Option<(Vec<bool>, String, String)> {
        let mut kinds = Vec::new();
        let (mut numbers, mut letters) = (String::new(), String::new());
        for (k, c) in w.chars().enumerate() {
            if c.is_ascii_digit() {
                numbers.push(c);
            } else if c.is_ascii_lowercase() {
                letters.push(if c == 'y' && k > 0 { 'i' } else { c });
            } else {
                return None;
            }
            let digit = c.is_ascii_digit();
            if kinds.last() != Some(&digit) {
                kinds.push(digit);
                if digit { numbers.push('|') }
            }
        }
        Some((kinds, numbers, letters))
    };
    match (shape(expected), shape(actual)) {
        (Some((k1, n1, l1)), Some((k2, n2, l2))) => {
            expected != actual && !n1.is_empty() && k1 == k2 && n1 == n2 && l1.len() >= 3
                && matches!((sound(&l1), sound(&l2)), (Some(x), Some(y)) if x == y)
        }
        _ => false,
    }
}
/// Two plain words heard as one word of about their joined sound ("main Heimdall" as
/// "Mainheimdahl", 25 Oct): a mishearing (`misheard`), counted as one.
/// `heard`: the parts are what was heard (one expected word heard as two), else the expected words.
fn fused(parts: &[String], whole: &str, names: &HashSet<String>, heard: bool) -> bool {
    // Each part a word of three letters or more: "my workers finish" heard "my work is finished" changed the words.
    parts.len() == 2 && !parts.iter().any(|p| protected(p) || contrast(p) || p.chars().count() < 3)
        && if heard { misheard(whole, &parts.concat(), names) } else { misheard(&parts.concat(), whole, names) }
}
/// A short Polish word written apart from the Polish word after it, heard as one word: the recognizer, hearing Polish
/// in an English sentence, joins a preposition to its noun (voice-drop sweep 27 Nov, P1: "z Dukajem" heard "Zdukayam",
/// "Zudukaiam" and "Zedukaiam", 27 Nov 17:31; the book title "Po piśmie" heard "Popishmie" and "Poppischmier", 16:03
/// and 17:30; each sentence went to the lighter voice). The first word is one of the short Polish words ("z", "w", "po",
/// "na", …), one of the two a name of the text (the first only mid-sentence), and the joined words look Polish unless
/// the first is never English ("z", "w", "ze", "po"). Compared by `polish_sounds`, a glide "j"/"y"/"i" between vowels left out on both sides;
/// at most one sound apart from five sounds, exact below.
fn polish_glued(parts: &[String], whole: &str, names: &HashSet<String>) -> bool {
    const SHORT: [&str; 13] = ["z", "w", "ze", "we", "po", "od", "za", "na", "do", "o", "u", "i", "a"];
    if parts.len() != 2 || !SHORT.contains(&parts[0].as_str()) || !whole.chars().all(char::is_alphabetic)
        || parts.iter().any(|p| protected(p)) || protected(whole) {
        return false;
    }
    let named = |w: &String| names.contains(w) || names.contains(&format!("^{w}"));
    let joined = parts.concat();
    let polish = joined.chars().any(|c| "ąćęłńóśźż".contains(c)) || ["sz", "cz", "rz", "dz"].iter().any(|d| joined.contains(d))
        || ["z", "w", "ze", "po"].contains(&parts[0].as_str());
    // A name of the text, not a capitalised first word ("We shipped …" is no Polish "we").
    if !(named(&parts[1]) || names.contains(&parts[0])) || !polish {
        return false;
    }
    // "aya" (a glide between vowels) is "a": "Dukajem" is heard "Dukayam" and "Dukaiam".
    let glide = |s: String| {
        let c: Vec<char> = s.chars().collect();
        let mut out: Vec<char> = Vec::new();
        for k in 0..c.len() {
            let between = c[k] == 'y' && k > 0 && c[k - 1] == 'a' && c.get(k + 1) == Some(&'a');
            if !between && !(c[k] == 'a' && out.last() == Some(&'a')) {
                out.push(c[k]);
            }
        }
        out.into_iter().collect::<String>()
    };
    let x = glide(polish_sounds(&joined, true, 'y'));
    [polish_sounds(whole, false, 'S'), polish_sounds(whole, false, 'y')].into_iter().map(glide).any(|y| {
        let (short, long) = (x.chars().count().min(y.chars().count()), x.chars().count().max(y.chars().count()));
        short >= 4 && edit_distance(&x, &y) <= usize::from(long >= 5)
    })
}
/// A name written as one word of several ("TobyNoSkillSon", a handle) heard as its parts, one of them spelled by sound
/// ("the user No Skilson", "the user or no Skillsun", "the user no skills and"; 9 Nov 11:58 to 13:22: four sentences went to the
/// lighter voice). Only a mixed-case or capitalised name of the expected text (`proper_nouns`), of eight letters or more,
/// heard as two to `MAX_PARTS` plain words whose joined sound is at most one sound from the name's: the parts may hold
/// "no" or "and", which belong to the name, never a digit.
fn name_split(parts: &[String], whole: &str, names: &HashSet<String>) -> bool {
    if !(2..=MAX_PARTS).contains(&parts.len()) || !names.contains(whole) || whole.chars().count() < 8
        || !parts.iter().all(|p| p.chars().all(|c| c.is_ascii_lowercase() || c == '\'')) {
        return false;
    }
    let plain = |w: &str| w.chars().filter(char::is_ascii_lowercase).collect::<String>();
    let joined = plain(&parts.concat());
    // The name's first part is heard whole: a split never starts inside the name.
    if joined.chars().take(3).ne(plain(whole).chars().take(3)) {
        return false;
    }
    match (sound(&joined), sound(&plain(whole))) {
        (Some(x), Some(y)) => edit_distance(&x, &y) <= 1,
        _ => false,
    }
}
/// The most words one compound may be heard as ("one for all").
const MAX_PARTS: usize = 4;
/// Words the recognizer writes for one another: homophones, and a word said in full that it writes short.
const SAME_SPEECH: [(&str, &str); 29] = [
    // Too short to sound out: "a full model add" heard "model ad" (2 Nov 02:49, all three takes).
    ("add", "ad"),
    ("i", "eye"),
    ("you", "u"),
    ("to", "too"),
    // "two" is a digit by now (`words`): "hide those too" heard "those two" (24 Oct 01:47, all three takes).
    ("to", "2"),
    ("too", "2"),
    // Written short by the recognizer (24 Oct: "Control Command M" heard "Ctrl Command M" on every take).
    ("control", "ctrl"),
    // The letter X said as a word ("X Premium" heard "ex premium", 24 Oct 00:42).
    ("x", "ex"),
    ("there", "their"),
    ("see", "sea"),
    ("be", "bee"),
    ("right", "write"),
    ("hear", "here"),
    ("versus", "vs"),
    // 24 Oct 12:19 and 12:20: each heard alike on two takes before the take was kept.
    ("passed", "past"),
    ("plain", "plane"),
    // 26 Oct: "won one and one was a tie" heard "1-1 and 1" on three takes; "your OK" heard "okay" (twice).
    ("won", "1"),
    ("ok", "okay"),
    // 25-26 Oct, 7 takes: one sound, two spellings.
    ("queued", "cued"),
    ("queue", "cue"),
    ("route", "root"),
    ("male", "mail"),
    // 31 Oct to 3 Nov, each rejected on two takes before the third was kept: "the worst wait" heard "weight", "it
    // heard back" heard "herd", and in Jarvis's British speech (no "r" before a consonant) "the cause" heard "cores".
    ("wait", "weight"),
    ("heard", "herd"),
    ("cause", "cores"),
    // Night 12–13 Nov sweep, each rejected on every take or twice before a take was kept: "Three to know." heard "3 to
    // no" (12 Nov 07:05, all three takes; the sentence went to the lighter voice), "from the Mac" heard "Mach" (11:24,
    // all three takes, with "metres"), "Is it MoE?" said "Moe" and heard "Mo" (09:31, all three takes), "where the
    // argument had a hole" heard "whole" (17:49, two takes). One sound each: the recognizer cannot tell them apart.
    // "know" heard "no" is `negation_heard`: one way only.
    ("mac", "mach"),
    ("moe", "mo"),
    ("hole", "whole"),
    // Voice-drop sweep 19 Nov: "mark as read" heard "markers red" (16 Nov 15:43, two takes): the past tense is the colour.
    ("read", "red"),
];
fn listed(expected: &str, actual: &str) -> bool {
    SAME_SPEECH.iter().any(|&(x, y)| (expected == x && actual == y) || (expected == y && actual == x))
        || negation_heard(expected, actual)
}
/// "know" heard "no" ("Three to know." heard "3 to no", 12 Nov 07:05: all three takes, and the sentence went to the
/// lighter voice). One way only: "no" heard "know" may be a dropped negation and stays a fault.
fn negation_heard(expected: &str, actual: &str) -> bool {
    expected == "know" && actual == "no"
}
/// The stem and clitic of a contraction: "it'll" is "it" and "ll". Negations ("isn't") are `protected`, not here.
fn contraction(word: &str) -> Option<(&str, &str)> {
    let (stem, clitic) = word.split_once('\'')?;
    (!stem.is_empty() && !clitic.is_empty() && !clitic.contains('\'')).then_some((stem, clitic))
}
/// What a clitic is said as in full ("'ll" is "will", "'s" is "is" or "has").
fn clitic_words(clitic: &str) -> &'static [&'static str] {
    match clitic {
        "ll" => &["will"],
        "ve" => &["have"],
        "d" => &["would", "had"],
        "re" => &["are"],
        "m" => &["am"],
        "s" => &["is", "has"],
        _ => &[],
    }
}
/// A contraction and its stem or clitic written apart: "I've" heard "I", "it's" heard "it" or "its", "it'll" heard
/// "will". The clitic "ll" is never dropped from its stem ("I'll" heard "I" would lose the future).
fn contraction_alike(expected: &str, actual: &str) -> bool {
    let stripped = |word: &str| word.replace('\'', "");
    if (expected.contains('\'') || actual.contains('\'')) && stripped(expected) == stripped(actual) {
        return true;
    }
    [(expected, actual), (actual, expected)].iter().any(|&(whole, part)| {
        contraction(whole).is_some_and(|(stem, clitic)| {
            (part == stem && clitic != "ll") || (clitic == "ll" && part == "will")
        })
    })
}
/// A word in British spelling written the American way, or back: "judgement" heard "judgment" (23 and 24 Oct, on
/// nearly every take: two retries before the take was kept), "centre", "offence", "colour", "organise", "travelled".
fn regional(expected: &str, actual: &str) -> bool {
    fn american(word: &str) -> String {
        let mut w = word.replace("dgement", "dgment");
        for (british, us) in [("isation", "ization"), ("ising", "izing"), ("ised", "ized"), ("ise", "ize"), ("ises", "izes"), ("yse", "yze"), ("ysed", "yzed"), ("ence", "ense"), ("tre", "ter"), ("tres", "ters"), ("ogue", "og"), ("lled", "led"), ("lling", "ling")] {
            // A doubled "l" only after an unstressed "e" ("travelled", "cancelling"), never "stalled" as "staled".
            let doubled = british.starts_with("ll");
            if let Some(stem) = w.strip_suffix(british).filter(|stem| stem.len() >= 3 && (!doubled || (stem.len() >= 4 && stem.ends_with('e')))) {
                w = format!("{stem}{us}");
                break;
            }
        }
        for ending in ["our", "ours", "oured", "ouring"] {
            if let Some(stem) = w.strip_suffix(ending).filter(|stem| stem.len() >= 3) {
                return format!("{stem}{}", ending.replacen("our", "or", 1));
            }
        }
        w
    }
    let plain = |w: &str| w.chars().count() >= 5 && w.chars().all(char::is_alphabetic) && !protected(w);
    expected != actual && plain(expected) && plain(actual) && american(expected) == american(actual)
}
/// Night 8 Nov log sweep, finding 5: one word written with and without its accents ("café" heard "cafe",
/// "patisserie" heard "pâtisserie"). The English recognizer writes plain letters, so on 6–7 Nov "café" alone rejected
/// 36 correct Jarvis takes: it is under five letters, so neither `near` nor `foreign_alike` (`rough`) compared it,
/// and `sound` takes plain letters only. Folded: marks dropped (NFKD) and "ł" as "l", nothing else changed.
fn accent_fold(word: &str) -> String {
    word.nfkd().filter(|c| !unicode_normalization::char::is_combining_mark(*c)).map(|c| match c {
        'ł' => 'l',
        'đ' => 'd',
        'ø' => 'o',
        c => c,
    })
    .collect()
}
fn accent_alike(expected: &str, actual: &str) -> bool {
    expected != actual && (!expected.is_ascii() || !actual.is_ascii()) && accent_fold(expected) == accent_fold(actual)
}
/// Night 11–12 Nov sweep: a Polish street or place name in an English reply, heard by the English recognizer in one
/// of its own spellings. On 11 Nov "Hoża" was heard "Hoja", "Hosa", "Hosha", "Hoxha" and "Hosher", "Zacisze"
/// "Zachisha", "Zatsusha" and "Zakisha", "Jeżyce" "Ježica" and "Ježice", "Starołęka" "Staroweka": 20 takes rejected,
/// each a 2-4 s retry, and one sentence went to the lighter voice. `foreign_alike` needs five sounds and Polish
/// letters, so short names ("Hoża") and names in plain letters ("Zacisze") were never compared.
///
/// Compared by `polish_sounds`, which hears as an English listener does: every hiss and hush ("s", "z", "sz", "ż",
/// "rz", "c", "cz", "ch" in English) is one sound, "ł", "w" and "v" one, nasal vowels plain. Only for a name of the
/// text (capitalised, `proper_nouns`) that looks Polish (Polish letters, or "sz", "cz", "rz"), never a protected word;
/// the sounds must match exactly under five sounds and within one from five.
fn polish_name_alike(expected: &str, actual: &str, names: &HashSet<String>) -> bool {
    let named = names.contains(expected) || names.contains(&format!("^{expected}"));
    // Night 13–14 Nov sweep: a Polish "j" after a vowel and before a consonant or the end marks a name too ("Pracuj"
    // heard "Pratsu", 13 Nov 13:12, all three takes rejected).
    let chars: Vec<char> = expected.chars().collect();
    let vowel_j = (1..chars.len()).any(|k| chars[k] == 'j' && "aeiouy".contains(chars[k - 1])
        && chars.get(k + 1).is_none_or(|c| !"aeiouy".contains(*c)));
    let polish = expected.chars().any(|c| "ąćęłńóśźż".contains(c)) || ["sz", "cz", "rz"].iter().any(|d| expected.contains(d)) || vowel_j;
    if !named || !polish || expected == actual || protected(actual) || actual.chars().count() < 3
        || !actual.chars().all(char::is_alphabetic) {
        return false;
    }
    let x = polish_sounds(expected, true, 'y');
    // An English "j" is a hush ("Hoża" heard "Hoja"); in a Slavic spelling it is the Polish "j" ("Jeżyce" heard
    // "Ježica"): both readings are tried.
    [polish_sounds(actual, false, 'S'), polish_sounds(actual, false, 'y')].iter().any(|y| {
        let (short, long) = (x.chars().count().min(y.chars().count()), x.chars().count().max(y.chars().count()));
        short >= 4 && edit_distance(&x, y) <= usize::from(long >= 5)
    })
}
/// A word's sounds as an English listener hears a Polish name (`polish_name_alike`): "S" for every sibilant or
/// affricate, "v" for "ł"/"w"/"v", "a" for each vowel group, other accents dropped. `polish` reads the word as Polish
/// ("ch" is "h", "c" is "ts", "j" is "y"); otherwise as an English spelling ("ch" and "c" before e/i/y hiss, an "r"
/// after a final vowel is silent, "j" is `j`).
fn polish_sounds(word: &str, polish: bool, j: char) -> String {
    let s: Vec<char> = accent_hush(word).chars().filter(|c| *c != '\'').collect();
    let vowel = |c: char| "aeiouyąęó".contains(c);
    let mut out: Vec<char> = Vec::new();
    let mut k = 0;
    while k < s.len() {
        let (c, next) = (s[k], s.get(k + 1).copied());
        let (code, used): (&str, usize) = match (c, next) {
            ('s', Some('z')) if polish && s.get(k + 2) == Some(&'c') && s.get(k + 3) == Some(&'z') => ("S", 4),
            ('c', Some('h')) if polish => ("h", 2),
            ('t', Some('c')) if s.get(k + 2) == Some(&'h') => ("S", 3),
            ('s' | 'c' | 'z', Some('h' | 'z')) | ('t', Some('s' | 'z')) => ("S", 2),
            ('r', Some('z')) if polish => ("S", 2),
            ('d', Some('z' | 'ż' | 'ź')) => ("dS", 2),
            ('c', Some('e' | 'i' | 'y')) if !polish => ("S", 1),
            ('c', _) if !polish => ("k", 1),
            ('s' | 'z' | 'c' | 'ś' | 'ź' | 'ż' | 'ć' | 'Š' | 'Ž' | 'Č', _) => ("S", 1),
            // An Albanian "xh" is the English "j" ("Hoża" heard "Hoxha").
            ('x', Some('h')) => ("S", 2),
            ('x', _) => ("kS", 1),
            ('j', _) if polish => ("y", 1),
            ('j', _) => (if j == 'S' { "S" } else { "y" }, 1),
            ('ł' | 'w' | 'v', _) => ("v", 1),
            ('ń', _) => ("n", 1),
            ('q', _) => ("k", 1),
            ('y', _) if !polish && k == 0 => ("y", 1),
            (c, _) if vowel(c) => ("a", 1),
            (c, _) => {
                let plain: String = c.to_string().nfkd().filter(char::is_ascii_alphanumeric).collect();
                k += 1;
                for c in plain.chars() {
                    if out.last() != Some(&c) {
                        out.push(c);
                    }
                }
                continue;
            }
        };
        for c in code.chars() {
            if out.last() != Some(&c) {
                out.push(c);
            }
        }
        k += used;
    }
    // A final "r" after a vowel is not said in Jarvis's British speech ("Hoża" heard "Hosher").
    if !polish && out.len() >= 3 && out.last() == Some(&'r') && out[out.len() - 2] == 'a' {
        out.pop();
    }
    out.into_iter().collect()
}
/// The Slavic hushing letters of other languages' spellings ("š", "ž", "č", as the recognizer may write a Polish name),
/// kept apart from the accents `polish_sounds` drops; every other letter unchanged.
fn accent_hush(word: &str) -> String {
    word.chars().map(|c| match c {
        'š' => 'Š',
        'ž' => 'Ž',
        'č' => 'Č',
        c => c,
    })
    .collect()
}
/// A plural written with its singular stem: "copy" heard "copies".
fn inflection(expected: &str, actual: &str) -> bool {
    let plural = |singular: &str, other: &str| {
        singular.len() >= 3 && singular.ends_with('y') && other == format!("{}ies", &singular[..singular.len() - 1])
    };
    plural(expected, actual) || plural(actual, expected)
}
/// The names of the expected text, lower case: a capitalised word that is not the first of its sentence, or a
/// mixed-case word such as "vLLM". A capitalised first word is kept as "^word": it may be a name, so it gets the
/// stricter test in `name_alike`. The recognizer cannot know names, so it spells them by sound.
fn proper_nouns(text: &str) -> HashSet<String> {
    let mut names = HashSet::new();
    let mut sentence_start = true;
    for token in text.split_whitespace() {
        let word: String = token.chars().filter(|c| c.is_alphanumeric() || *c == '\'').collect();
        let capital = word.chars().next().is_some_and(char::is_uppercase);
        let inside = word.chars().skip(1).any(char::is_uppercase);
        if inside || (capital && !sentence_start) {
            names.insert(word.to_lowercase());
        } else if capital {
            names.insert(format!("^{}", word.to_lowercase()));
        }
        sentence_start = token.ends_with(['.', '?', '!']);
    }
    names
}
/// A name heard as another spelling of its sound: the same first letter and at most one sound apart, or, for a name
/// that is not the first word of its sentence, the same first two letters and at most two sounds apart ("Shure"
/// heard "Shaw", "Franquen" heard "Franken"). "Quim" for "Qwen" is not the same name.
fn name_alike(expected: &str, actual: &str, names: &HashSet<String>) -> bool {
    let inside = names.contains(expected);
    let first = names.contains(&format!("^{expected}"));
    if !(inside || first) || expected.chars().count() < 4 || actual.chars().count() < 4 {
        return false;
    }
    // A soft "g" is a "j" ("Jina" heard "Gina" and "Gena", 3 Nov 03:11: two sentences, three takes).
    let soft = |w: &str| match w.strip_prefix('g') {
        Some(rest) if rest.starts_with(['e', 'i', 'y']) => format!("j{rest}"),
        _ => w.to_owned(),
    };
    let (expected, actual) = (&soft(expected)[..], &soft(actual)[..]);
    if expected.chars().next() != actual.chars().next() {
        return false;
    }
    let (Some(x), Some(y)) = (sound(expected), sound(actual)) else {
        return false;
    };
    let distance = edit_distance(&x, &y);
    distance <= 1 || (inside && distance <= 2 && expected.chars().take(2).eq(actual.chars().take(2)))
}
fn edit_distance(a: &str, b: &str) -> usize {
    let (x, y): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
    let mut row: Vec<usize> = (0..=y.len()).collect();
    for (i, cx) in x.iter().enumerate() {
        let mut previous = row[0];
        row[0] = i + 1;
        for (j, cy) in y.iter().enumerate() {
            let next = (previous + usize::from(cx != cy)).min(row[j] + 1).min(row[j + 1] + 1);
            previous = row[j + 1];
            row[j + 1] = next;
        }
    }
    row[y.len()]
}
/// The same letters split into words differently: "Qwen3 TTS" heard "Qwen 3TTS". Numbers and negations are never
/// respaced; the words must hold at least four letters.
fn respaced(expected: &[String], actual: &[String]) -> bool {
    let (left, right) = (expected.concat(), actual.concat());
    left == right
        && left.chars().filter(|c| c.is_alphabetic()).count() >= 4
        && expected.iter().chain(actual).all(|w| !digits(w) && !(protected(w) && w.chars().all(char::is_alphabetic)))
}
/// A currency word said after its amount: the recognizer writes "$20" for "twenty" in a list where the unit is said once
/// ("twelve and twenty-five dollars" heard "$12 and $25"). The amount is the same, so the unit is free.
fn unit_after_number(words: &[String], at: usize) -> bool {
    // Also after a spelled magnitude: "70 billion a month" heard "$70 billion a month" (2 Nov 15:46, two takes).
    let amount = at >= 1
        && (digits(&words[at - 1]) || (at >= 2 && digits(&words[at - 2]) && matches!(words[at - 1].as_str(), "million" | "billion")));
    amount && matches!(words[at].as_str(), "dollar" | "euro" | "pound" | "złoty")
}
/// The spelling the recognizer may use for the same spoken word, if any.
fn spelling_alike(expected: &str, actual: &str, names: &HashSet<String>) -> Option<&'static str> {
    if listed(expected, actual) {
        Some("homophone")
    } else if contraction_alike(expected, actual) {
        Some("contraction")
    } else if inflection(expected, actual) {
        Some("inflection")
    } else if regional(expected, actual) {
        Some("regional")
    } else if name_alike(expected, actual, names) {
        Some("name")
    } else if accent_alike(expected, actual) {
        Some("accent")
    } else if polish_name_alike(expected, actual, names) {
        Some("polish name")
    } else if leet_alike(expected, actual) {
        Some("letters")
    } else if digit_syllable(expected, actual, names) {
        Some("digit syllable")
    } else if hum(expected).is_some() && hum(expected) == hum(actual) {
        Some("interjection")
    } else if letter_name(expected) == Some(actual) || letter_name(actual) == Some(expected) || lone_letter_said(expected, actual) {
        // "queue" heard "Q"; "c" heard "see".
        Some("letter")
    } else {
        None
    }
}
/// A hum written with any number of letters: "hm", "hmm" and "hmmm" are one sound, as are "mm" and "mmm" (night 12–13
/// Nov sweep: "mm-hm" heard "mm-hmm" rejected six takes and "saying mm" heard "mmm" one, 12 Nov 06:56 to 14:17, each a
/// 2-4 s retry). "m" alone is an abbreviation (`m`), never a hum.
fn hum(word: &str) -> Option<&'static str> {
    let rest = word.trim_start_matches('h');
    let hs = word.len() - rest.len();
    if hs > 1 || rest.len() < 1 + usize::from(hs == 0) || !rest.chars().all(|c| c == 'm') {
        return None;
    }
    Some(if hs == 1 { "hmm" } else { "mm" })
}
/// A name with a digit standing for a letter ("Solv3R" said "solver"): the expected word has one digit between letters
/// (at least three before it, one or two after), and the heard word is its letters with the digit read as the letter it
/// looks like, or sounds alike (8 Nov 05:45 and 09:30: four sentences of "Solv3R" went to the lighter voice, two of
/// them heard "solver's" and "Solva"). A digit after the letters ("DINOv3") or before a unit-like tail ("CoLa3D") is
/// no such name.
fn leet_alike(expected: &str, actual: &str) -> bool {
    let (stem, tail) = match expected.strip_suffix("'s") { Some(stem) => (stem, "'s"), None => (expected, "") };
    let chars: Vec<char> = stem.chars().collect();
    let Some(at) = chars.iter().position(char::is_ascii_digit) else { return false };
    let after = &chars[at + 1..];
    if at < 3 || !chars[..at].iter().all(char::is_ascii_lowercase) || !(1..=2).contains(&after.len())
        || !after.iter().all(char::is_ascii_lowercase) || matches!(after, ['d'] | ['k'] | ['g'] | ['x'] | ['b'] | ['m']) {
        return false;
    }
    let letter = match chars[at] { '0' => 'o', '1' => 'i', '3' => 'e', '4' => 'a', '5' => 's', '7' => 't', _ => return false };
    let decoded: String = chars[..at].iter().chain([letter].iter()).chain(after).collect::<String>() + tail;
    decoded == actual || sounds_alike(&decoded, actual)
}
/// A syllable of a name heard as digits (voice-drop sweep 19 Nov, W5: "VMware FortiGate" heard "VMware 40gate" on all
/// three takes, 17 Nov 12:36, lighter voice): the heard word's digits read as their number word ("fortygate") sound like
/// the written name. Only for a name of the text (`proper_nouns`) written without digits, heard with letters too: a
/// real number ("costs 14" heard "costs 40") is never compared so.
fn digit_syllable(expected: &str, actual: &str, names: &HashSet<String>) -> bool {
    const ONES: [&str; 20] = ["zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine", "ten", "eleven",
        "twelve", "thirteen", "fourteen", "fifteen", "sixteen", "seventeen", "eighteen", "nineteen"];
    const TENS: [&str; 10] = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];
    if !(names.contains(expected) || names.contains(&format!("^{expected}")))
        || expected.chars().any(|c| c.is_ascii_digit())
        || !actual.chars().any(|c| c.is_ascii_digit())
        || !actual.chars().any(|c| c.is_alphabetic())
        || !actual.chars().all(|c| c.is_ascii_alphanumeric())
    {
        return false;
    }
    let mut spelled = String::new();
    let mut run = String::new();
    for c in actual.chars().chain(std::iter::once(' ')) {
        if c.is_ascii_digit() {
            run.push(c);
            continue;
        }
        if !run.is_empty() {
            let Ok(n) = run.parse::<usize>() else { return false };
            match n {
                0..=19 => spelled.push_str(ONES[n]),
                20..=99 => {
                    spelled.push_str(TENS[n / 10]);
                    if n % 10 > 0 { spelled.push_str(ONES[n % 10]) }
                }
                _ => return false,
            }
            run.clear();
        }
        if c != ' ' {
            spelled.push(c);
        }
    }
    sounds_alike(expected, &spelled) || polish_name_alike(expected, &spelled, names)
}
pub fn check(expected: &str, transcript: &str) -> Value {
    let a = words(expected);
    let b = words(transcript);
    if a.is_empty() || a.len() > 256 || b.len() > 256 {
        return json!({"accepted":false,"reason":"empty or oversized word sequence"});
    }
    // A currency word after its amount is free in the alignment (`unit_after_number`), so it is no repeat either: "650
    // dollars a day or nearly 20,000 a month" heard "$650 a day or nearly $20,000 a month" has "dollar a" twice (24 Oct
    // 03:23 and 23 Oct 01:25: all three takes rejected as repeated).
    // A unit the sentence says with one of its numbers, heard again with another number of it (voice-drop sweep 27 Nov,
    // N1: "72 to 84% … from 18 to around 75" heard "… around 75%", 27 Nov 13:06, three takes and the lighter voice). The
    // listener hears the same figures; a unit the sentence never says ("90 of the top 300" said "90 percent") stays a
    // fault, and so does one that replaced a word.
    let units: HashSet<String> = (1..a.len()).filter(|&k| digits(&a[k - 1]) && unit(&a[k], true).is_some()).map(|k| a[k].clone()).collect();
    // Only after a number the sentence leaves bare at a clause's end (night 1127 review: "3 items, 10%" heard "3% items"
    // is a changed figure, not a repeated unit).
    let bare: HashSet<String> = (0..a.len())
        .filter(|&k| digits(&a[k]) && a.get(k + 1).is_none_or(|next| ["and", "or", "but", "so", "then", "while"].contains(&next.as_str())))
        .map(|k| a[k].clone())
        .collect();
    let carried = |w: &[String], at: usize| at >= 1 && digits(&w[at - 1]) && bare.contains(&w[at - 1]) && units.contains(&w[at]);
    let unit_after_number = |w: &[String], at: usize| unit_after_number(w, at) || carried(w, at);
    let spoken = |w: &[String]| (0..w.len()).filter(|&k| !unit_after_number(w, k) && w[k] != RANGE).map(|k| w[k].clone()).collect::<Vec<_>>();
    // Edit distance in words, where the recognizer's other spellings of what was said cost nothing: a compound
    // written as one word or up to four ("pull-down"/"pulldown", "13 51"/"1351", "OneForAll"/"one for all"), a Roman
    // numeral, an inflected ending (`near`) and a word that sounds the same (`sounds_alike`: "cache"/"cash"). Measured
    // 18–19 Oct: each of these rejected all three Jarvis takes of a correctly spoken sentence and switched the user's
    // reply to the lighter voice.
    let names = proper_nouns(expected);
    let mut costs = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    // A `RANGE` is free here too: "4-1, what a game" heard "1, what a game" dropped one word, not two.
    for i in 1..=a.len() {
        costs[i][0] = costs[i - 1][0] + usize::from(a[i - 1] != RANGE);
    }
    for j in 1..=b.len() {
        costs[0][j] = costs[0][j - 1] + usize::from(b[j - 1] != RANGE);
    }
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            let free = same(&a[i - 1], &b[j - 1])
                || near(&a[i - 1], &b[j - 1])
                || sounds_alike(&a[i - 1], &b[j - 1])
                || foreign_alike(&a[i - 1], &b[j - 1])
                || spelling_alike(&a[i - 1], &b[j - 1], &names).is_some();
            let mut cost = (costs[i - 1][j - 1] + usize::from(!free))
                .min(costs[i - 1][j] + 1)
                .min(costs[i][j - 1] + 1);
            for k in 2..=MAX_PARTS {
                if i >= k && (joined(&a[i - k..i], &b[j - 1]) || heard_joined(&a[i - k..i], &b[j - 1]) || fused(&a[i - k..i], &b[j - 1], &names, false)
                    || polish_glued(&a[i - k..i], &b[j - 1], &names)) {
                    cost = cost.min(costs[i - k][j - 1]);
                }
                if j >= k && (joined(&b[j - k..j], &a[i - 1]) || fused(&b[j - k..j], &a[i - 1], &names, true)
                    || name_split(&b[j - k..j], &a[i - 1], &names)) {
                    cost = cost.min(costs[i - 1][j - k]);
                }
                for m in 2..=MAX_PARTS {
                    if i >= k && j >= m && respaced(&a[i - k..i], &b[j - m..j]) {
                        cost = cost.min(costs[i - k][j - m]);
                    }
                }
            }
            if unit_after_number(&b, j - 1) || b[j - 1] == RANGE {
                cost = cost.min(costs[i][j - 1]);
            }
            if a[i - 1] == RANGE {
                cost = cost.min(costs[i - 1][j]);
            }
            costs[i][j] = cost;
        }
    }
    let (mut i, mut j) = (a.len(), b.len());
    let (mut insertions, mut deletions, mut substitutions) = (0, 0, 0);
    let mut critical = false;
    let mut harmless = true;
    let mut edits = Vec::new();
    let mut spellings = Vec::new();
    let mut positions = vec![None; b.len()];
    // The final expected word is the final word heard: exactly, as a compound or a numeral, or as an ending that is
    // not shorter than the expected one.
    let mut last_word = None;
    // The final word was heard as another word (not cut): `keepable` may still keep such a take.
    let mut last_misheard = false;
    // Words heard as another spelling of their sound (`misheard`): a few pass.
    let mut misheard_words = 0;
    // Of them, substitutions (counted in `substitutions` too).
    let mut misheard_subs = 0;
    while i > 0 || j > 0 {
        let here = costs[i][j];
        let step = if i > 0 && j > 0 && same(&a[i - 1], &b[j - 1]) && here == costs[i - 1][j - 1] {
            if a[i - 1] != b[j - 1] {
                let kind = if a[i - 1] == "m" || b[j - 1] == "m" { "abbreviation" } else { "numeral" };
                spellings.push(json!({"kind":kind,"expected":a[i-1],"actual":b[j-1]}));
            }
            positions[j - 1] = Some(i - 1);
            i -= 1;
            j -= 1;
            true
        } else if i > 0 && j > 0 && spelling_alike(&a[i - 1], &b[j - 1], &names).is_some() && here == costs[i - 1][j - 1] {
            let kind = spelling_alike(&a[i - 1], &b[j - 1], &names).unwrap_or("spelling");
            spellings.push(json!({"kind":kind,"expected":a[i-1],"actual":b[j-1]}));
            positions[j - 1] = Some(i - 1);
            i -= 1;
            j -= 1;
            true
        } else if i > 0 && a[i - 1] == RANGE && here == costs[i - 1][j] {
            i -= 1;
            true
        } else if j > 0 && b[j - 1] == RANGE && here == costs[i][j - 1] {
            j -= 1;
            true
        } else if j > 0 && unit_after_number(&b, j - 1) && here == costs[i][j - 1] {
            spellings.push(json!({"kind":"unit","actual":b[j-1]}));
            j -= 1;
            true
        } else if let Some(k) = (2..=MAX_PARTS).find(|&k| i >= k && j > 0 && (joined(&a[i - k..i], &b[j - 1]) || heard_joined(&a[i - k..i], &b[j - 1]) || fused(&a[i - k..i], &b[j - 1], &names, false)
            || polish_glued(&a[i - k..i], &b[j - 1], &names)) && here == costs[i - k][j - 1]) {
            let exact = joined(&a[i - k..i], &b[j - 1]) || heard_joined(&a[i - k..i], &b[j - 1]);
            misheard_words += usize::from(!exact);
            spellings.push(json!({"kind":if exact { "joined" } else { "fused" },"expected":a[i-k..i].join(" "),"actual":b[j-1]}));
            positions[j - 1] = Some(i - 1);
            i -= k;
            j -= 1;
            true
        } else if let Some(k) = (2..=MAX_PARTS).find(|&k| i > 0 && j >= k && (joined(&b[j - k..j], &a[i - 1]) || fused(&b[j - k..j], &a[i - 1], &names, true)
            || name_split(&b[j - k..j], &a[i - 1], &names)) && here == costs[i - 1][j - k]) {
            let exact = joined(&b[j - k..j], &a[i - 1]);
            misheard_words += usize::from(!exact);
            let kind = if exact { "split" } else if fused(&b[j - k..j], &a[i - 1], &names, true) { "fused" } else { "name_split" };
            spellings.push(json!({"kind":kind,"expected":a[i-1],"actual":b[j-k..j].join(" ")}));
            for position in &mut positions[j - k..j] {
                *position = Some(i - 1);
            }
            i -= 1;
            j -= k;
            true
        } else if let Some((k, m)) = (2..=MAX_PARTS)
            .flat_map(|k| (2..=MAX_PARTS).map(move |m| (k, m)))
            .find(|&(k, m)| i >= k && j >= m && respaced(&a[i - k..i], &b[j - m..j]) && here == costs[i - k][j - m])
        {
            spellings.push(json!({"kind":"respaced","expected":a[i-k..i].join(" "),"actual":b[j-m..j].join(" ")}));
            for (t, position) in positions[j - m..j].iter_mut().enumerate() {
                *position = Some(i - k + t.min(k - 1));
            }
            i -= k;
            j -= m;
            true
        } else if i > 0 && j > 0 && sounds_alike(&a[i - 1], &b[j - 1]) && here == costs[i - 1][j - 1] {
            // The same sound spelled another way: the whole word was said.
            spellings.push(json!({"kind":"sound","expected":a[i-1],"actual":b[j-1]}));
            positions[j - 1] = Some(i - 1);
            i -= 1;
            j -= 1;
            true
        } else if i > 0 && j > 0 && foreign_alike(&a[i - 1], &b[j - 1]) && here == costs[i - 1][j - 1] {
            spellings.push(json!({"kind":"foreign","expected":a[i-1],"actual":b[j-1]}));
            positions[j - 1] = Some(i - 1);
            i -= 1;
            j -= 1;
            true
        } else if i > 0 && j > 0 && near(&a[i - 1], &b[j - 1]) && here == costs[i - 1][j - 1] {
            spellings.push(json!({"kind":"ending","expected":a[i-1],"actual":b[j-1]}));
            // As the final word, a shorter spelling is a cut tail ("processes" heard as "process").
            let complete = b[j - 1].chars().count() >= a[i - 1].chars().count();
            positions[j - 1] = Some(i - 1);
            i -= 1;
            j -= 1;
            complete
        } else if i > 0 && j > 0 && here == costs[i - 1][j - 1] + 1 {
            // Heard as a whole word of about its length, never a noise word or a stub: "…press done" cut to
            // "…press the" is a cut, not a mishearing.
            // As the final word, never shorter: "models" heard "model" is a cut tail (review, night 1027).
            let whole = !noise(&b[j - 1]) && b[j - 1].chars().count() >= a[i - 1].chars().count();
            last_misheard |= last_word.is_none() && whole;
            let alike = misheard(&a[i - 1], &b[j - 1], &names);
            misheard_words += usize::from(alike);
            misheard_subs += usize::from(alike);
            substitutions += 1;
            critical |= protected(&a[i - 1]) || protected(&b[j - 1]);
            harmless &= (noise(&a[i - 1]) && noise(&b[j - 1])) || alike;
            edits.push(json!({"kind":"substitution","expected":a[i-1],"actual":b[j-1],"misheard":alike}));
            // Aligned, for the repeat check: "Claude Code … Claude Code" heard "clawed code" twice is no repeat.
            positions[j - 1] = Some(i - 1);
            i -= 1;
            j -= 1;
            // The final word heard as another spelling of its sound, not shorter: said.
            alike && whole
        } else if i > 0 && here == costs[i - 1][j] + 1 {
            deletions += 1;
            critical |= protected(&a[i - 1]);
            harmless &= noise(&a[i - 1]);
            edits.push(json!({"kind":"deletion","expected":a[i-1]}));
            i -= 1;
            false
        } else {
            insertions += 1;
            critical |= protected(&b[j - 1]);
            harmless &= noise(&b[j - 1]);
            edits.push(json!({"kind":"insertion","actual":b[j-1]}));
            j -= 1;
            false
        };
        last_word.get_or_insert(step);
    }
    let last_word = last_word.unwrap_or(false);
    // Repeats are judged on what was heard where it aligns: each heard word stands for the expected word it was heard
    // as (one expected word heard as several counts once), so only words with no place in the sentence can repeat.
    // Comparing raw heard words rejected "Claude Code … Claude Code" heard "clawed code" twice (25 Oct, 7 takes).
    let mut mapped: Vec<String> = Vec::new();
    for (k, w) in b.iter().enumerate() {
        match positions[k] {
            Some(at) if k > 0 && positions[k - 1] == Some(at) => {}
            Some(at) => mapped.push(a[at].clone()),
            None => mapped.push(w.clone()),
        }
    }
    let repeat = repeated_run(&spoken(&a), &spoken(&mapped));
    let immediate_repeat = b.windows(2).enumerate().any(|(j, pair)| {
        pair[0] == pair[1]
            && !matches!((positions[j],positions[j+1]),(Some(left),Some(right)) if right==left+1 || right==left || (right==left+2 && a[left+1]==RANGE))
    });
    edits.reverse();
    spellings.reverse();
    let errors = insertions + deletions + substitutions;
    let said = a.iter().filter(|w| *w != RANGE).count().max(1);
    let wer = errors as f64 / said as f64;
    // One dropped or added "a"/"the" never fails a sentence, however short (20 Oct: "The backup is …" heard as
    // "Backup is …" rejected all three takes at 1 in 11 words). Words heard as another spelling of their sound count
    // apart: at most `misheard_limit` of them.
    let slips = errors - misheard_subs;
    let few = (slips as f64 / said as f64 <= MAX_WORD_ERROR_RATE || slips <= 1) && misheard_words <= misheard_limit(said);
    json!({"accepted":last_word && !repeat && !immediate_repeat && !critical && harmless && few,"last_word":last_word,"insertions":insertions,"deletions":deletions,"substitutions":substitutions,"wer":wer,"max_wer":MAX_WORD_ERROR_RATE,"unexpected_repeat":repeat || immediate_repeat,"immediate_repeat":immediate_repeat,"protected_edit":critical,"harmless_edits":harmless,"edits":edits,"misheard_words":misheard_words,"spellings":spellings,"expected_words":said,"last_misheard":last_misheard,"transcript":transcript})
}
/// How many words a take may have heard as another spelling of their sound and still pass: one, two from eight words,
/// three from sixteen.
fn misheard_limit(words: usize) -> usize {
    match words { 0..8 => 1, 8..16 => 2, _ => 3 }
}
/// A plain word the recognizer heard as another spelling of about the same sound: "billed"/"built", "abliterated"/
/// "obliterated", "Sol"/"soul", "fix"/"fixed" (night 1027: of 602 logged rejections, 20-27 Oct, none of the 16 real voice faults was a
/// plain word heard as another; they were dropped words and wrong numbers). The same first letter or first sound (or
/// both a vowel), never a cut start of the word ("centre"/"cent"), and close sounds: a word of four letters or fewer
/// only with the same sound (a name: the same rough sound), a longer one at most one sound apart, two from seven, three
/// from nine. Never a negation, number, unit, ordinal, noise or `contrast` word: those change what was said.
fn misheard(expected: &str, actual: &str, names: &HashSet<String>) -> bool {
    if function_alike(expected, actual) {
        return true;
    }
    let plain = |w: &str| w.chars().count() >= 2 && w.chars().all(|c| c.is_alphabetic() || c == '\'') && !protected(w) && !contrast(w) && !noise(w);
    if !plain(expected) || !plain(actual) || expected == actual {
        return false;
    }
    // A short stem with its plural or past ending ("fix"/"fixed", "test"/"tests", "bit"/"bits": 39 takes rejected,
    // 20-26 Oct). As the final word the shorter spelling is still a cut (`check`).
    let ending = |stem: &str, longer: &str| stem.chars().count() >= 3 && longer.strip_prefix(stem).is_some_and(|e| matches!(e, "s" | "es" | "ed" | "d"));
    if ending(expected, actual) || ending(actual, expected) {
        return true;
    }
    // A word inside the other at its end, or with a negating start: "available"/"unavailable", "active"/"inactive"
    // say the opposite (review, night 1027: both passed by the vowel start and two sounds apart).
    let (short, long) = if expected.chars().count() <= actual.chars().count() { (expected, actual) } else { (actual, expected) };
    let negated = ["un", "in", "im", "il", "ir", "non", "dis"]
        .iter()
        .filter_map(|p| long.strip_prefix(p))
        .any(|rest| rest == short || (short.chars().count() >= 4 && edit_distance(rest, short) <= 1));
    if long.ends_with(short) || negated {
        return false;
    }
    if expected.starts_with(actual) && actual.chars().count() + 2 <= expected.chars().count() {
        return false;
    }
    let name = names.contains(expected) || names.contains(&format!("^{expected}"));
    if expected.chars().count() <= 4 || actual.chars().count() <= 4 {
        return matches!((sound(expected), sound(actual)), (Some(x), Some(y)) if x == y) || (name && rough(expected) == rough(actual));
    }
    let (x, y) = match (sound(expected), sound(actual)) {
        (Some(x), Some(y)) => (x, y),
        // Letters outside English: their rough sounds.
        _ => (rough(expected), rough(actual)),
    };
    let vowel = |c: Option<char>| c.is_some_and(|c| "aeiouyąęó".contains(c));
    let first = |w: &str| w.chars().next();
    let starts = first(expected) == first(actual) || x.chars().next() == y.chars().next() || (vowel(first(expected)) && vowel(first(actual)));
    let longest = x.chars().count().max(y.chars().count());
    let apart = edit_distance(&x, &y);
    starts && (apart <= 1 || (apart <= 2 && longest >= 7) || (apart <= 3 && longest >= 9))
}
/// Short function words the recognizer hears for one another in Jarvis's British speech: "an" and "and" (voice-drop
/// sweep 14 Nov, 13:51 and 19:08: "an app" heard "and app"), "or" heard "all" (19:08, no "r": "aw"). Like any word heard
/// as another spelling of its sound they count toward `misheard_limit`, never free; "and" heard "in" stays a fault.
fn function_alike(expected: &str, actual: &str) -> bool {
    matches!((expected, actual), ("an", "and") | ("and", "an") | ("or", "all"))
}
/// The one word a rejected take got wrong, when that was its only fault: a single substitution of an unprotected
/// plain word, the final word right, nothing cut or repeated. `(expected, heard)`.
pub fn lone_substitution(evidence: &Value) -> Option<(String, String)> {
    let clean = evidence["accepted"] == false
        && evidence["last_word"] == true
        && evidence["unexpected_repeat"] == false
        && evidence["protected_edit"] == false
        && evidence["insertions"] == 0
        && evidence["deletions"] == 0
        && evidence["substitutions"] == 1;
    let edit = evidence["edits"].as_array().filter(|e| clean && e.len() == 1)?.first()?;
    let (expected, heard) = (edit["expected"].as_str()?, edit["actual"].as_str()?);
    let plain = |w: &str| !w.is_empty() && w.chars().all(|c| c.is_alphabetic() || c == '\'');
    if !plain(expected) || !plain(heard) || contrast(expected) || contrast(heard) {
        return None;
    }
    // A mishearing of that word, never an unrelated one: the same first letter or first sound ("queued"/"cued"), at
    // most two sounds (or letters, for a word too short to sound out) apart, and about the same length.
    let first = |w: &str| sound(w).and_then(|s| s.chars().next());
    let starts = expected.chars().next() == heard.chars().next() || matches!((first(expected), first(heard)), (Some(x), Some(y)) if x == y);
    let apart = match (sound(expected), sound(heard)) {
        (Some(x), Some(y)) => edit_distance(&x, &y),
        _ => edit_distance(expected, heard),
    };
    let lengths = expected.chars().count().abs_diff(heard.chars().count());
    (starts && apart <= 2 && lengths <= 2).then(|| (expected.to_string(), heard.to_string()))
}
/// Words whose sound-alike is often their opposite or another value ("start"/"stop", "June"/"July"): a take that
/// changes one is never kept by `accept_repeated_lone_word`.
fn contrast(word: &str) -> bool {
    matches!(
        word,
        "on" | "off" | "in" | "out" | "up" | "down" | "yes" | "start" | "stop" | "open" | "close" | "closed" | "more" | "less"
            | "before" | "after" | "with" | "without" | "can" | "will" | "won't" | "now" | "later" | "add" | "added"
            | "monday" | "tuesday" | "wednesday" | "thursday" | "friday" | "saturday" | "sunday"
            | "january" | "february" | "march" | "april" | "may" | "june" | "july" | "august" | "september"
            | "october" | "november" | "december"
    )
}
/// A take rejected only for the same lone word (`lone_substitution`) as an earlier take of the same sentence: two
/// takes with different seeds failed on that word alike, so the recognizer cannot spell it ("ack" heard "act", "at", "AC"
/// on every take, 22 Oct: each switched a correct sentence to the lighter voice). The take is accepted and its
/// evidence names the word. `earlier` holds the lone words of the sentence's rejected takes so far; a new one is added.
pub fn accept_repeated_lone_word(evidence: &mut Value, earlier: &mut Vec<String>) -> bool {
    let Some((expected, heard)) = lone_substitution(evidence) else { return false };
    if !earlier.contains(&expected) {
        earlier.push(expected);
        return false;
    }
    evidence["accepted"] = true.into();
    if let Some(spellings) = evidence["spellings"].as_array_mut() {
        spellings.push(json!({"kind":"repeated","expected":expected,"actual":heard}));
    }
    true
}
/// Words a rejected take may have wrong and still be kept after Jarvis's last retry: one, or two in a sentence of
/// eight words or more.
fn keep_limit(words: usize) -> usize {
    if words >= 8 { 2 } else { 1 }
}
/// Whether Jarvis's rejected take of a sentence is still his to say once every retry is spent, and if so how many
/// words it got wrong (fewer is better). "It changed your voice to the lighter version": every
/// one of that night's switches was a take the recognizer misheard (a name, "Ctrl", "20th", "too" as "two"), never a
/// broken one. A kept take is complete (its final word heard, or heard as another whole word of about its length),
/// repeats nothing, and only has words heard as other words: at most `keep_limit` of them, none of them a negation,
/// number, unit, ordinal or `contrast` word. A dropped or added word is never kept: skipping words is how the voice
/// fails, and the check exists to catch it (review 24 Oct).
pub fn keepable(evidence: &Value) -> Option<usize> {
    let edits = evidence["edits"].as_array()?;
    let words = evidence["expected_words"].as_u64()? as usize;
    let complete = evidence["last_word"] == true || evidence["last_misheard"] == true;
    if evidence["unexpected_repeat"] != false || !complete || edits.is_empty() || edits.len() > keep_limit(words) {
        return None;
    }
    edits
        .iter()
        .all(|e| e["kind"] == "substitution" && !meaning_changed(&e["expected"], &e["actual"]))
        .then_some(edits.len())
}
/// How far a take is from the sentence, for the last resort (bug note 2026-11-27T13-08-22, Drama 3
/// speaks every sentence, and a voice never changes mid-reply): once every retry is spent and no take is `keepable`,
/// Jarvis says the heard take that scores lowest rather than hand the sentence to the lighter voice. Its wrong, dropped
/// and added words, two more for a cut end and two more for a repeat; an accepted take (its verdict came too late) is
/// 0. A take the verifier never heard, one that changed a number, unit or negation, and one with more than half its
/// words wrong have no score: they are never said (the check fails closed).
pub fn last_resort_score(evidence: &Value) -> Option<usize> {
    let count = |k: &str| evidence[k].as_u64();
    let (i, d, s) = (count("insertions")?, count("deletions")?, count("substitutions")?);
    if evidence["accepted"] == true {
        return Some(0);
    }
    // Never a take that changed a number, unit or negation, or lost half the sentence: the lighter voice says that
    // sentence right (review: "Don't delete the backup" heard "Delete the backup" on every take scored 1).
    if evidence["protected_edit"] != false || evidence["wer"].as_f64().is_none_or(|w| w > 0.5) {
        return None;
    }
    let complete = evidence["last_word"] == true || evidence["last_misheard"] == true;
    Some((i + d + s) as usize + if complete { 0 } else { 2 } + if evidence["unexpected_repeat"] == false { 0 } else { 2 })
}
/// Whether a word heard as another may have changed what was said: a negation, number, unit or ordinal on either side,
/// or one `contrast` word heard as another ("start"/"stop", "in"/"on"). A contrast word heard as a plain word is a
/// mishearing ("in Downloads" heard "and downloads" on all three takes, 4 Nov 01:41: the sentence went to the lighter
/// voice).
fn meaning_changed(expected: &Value, actual: &Value) -> bool {
    match (expected.as_str(), actual.as_str()) {
        (Some(x), Some(y)) => protected(x) || protected(y) || (contrast(x) && contrast(y)),
        _ => true,
    }
}
/// Whether the recognizer could hear one word as the other: the same first letter or sound (or both a vowel), at most
/// two sounds apart, and neither the other with a negating start or end cut off ("lock"/"unlock", "abled"/"disabled").
/// "passed" heard "failed" on two takes was said "failed" (review 4 Nov).
fn heard_alike(expected: &str, actual: &str) -> bool {
    let (short, long) = if expected.chars().count() <= actual.chars().count() { (expected, actual) } else { (actual, expected) };
    let negated = ["un", "in", "im", "il", "ir", "non", "dis", "en"].iter().filter_map(|p| long.strip_prefix(p)).any(|rest| rest == short);
    if negated || (long != short && long.ends_with(short) && short.chars().count() >= 3) {
        return false;
    }
    let vowel = |c: Option<char>| c.is_some_and(|c| "aeiouy".contains(c));
    let first = |w: &str| w.chars().next();
    let sounds = (sound(expected), sound(actual));
    // Letters a name may start with by one sound: "Jarovit"/"Yarovit", "Jina"/"Gina", "Vela"/"Wela".
    let class = |c: Option<char>| c.map(|c| match c { 'j' | 'y' | 'g' => 'j', 'v' | 'w' => 'v', 'c' | 'k' | 'q' => 'k', c => c });
    let starts = class(first(expected)) == class(first(actual))
        || matches!(&sounds, (Some(x), Some(y)) if x.chars().next() == y.chars().next())
        || (vowel(first(expected)) && vowel(first(actual)));
    let apart = match sounds {
        (Some(x), Some(y)) => edit_distance(&x, &y),
        _ => edit_distance(expected, actual),
    };
    starts && apart <= 2
}
/// The edits a take was rejected for, without the check's own notes: what two takes must share to agree.
fn edit_set(evidence: &Value) -> Option<Vec<(String, String, String)>> {
    let field = |e: &Value, k: &str| e[k].as_str().unwrap_or("").to_owned();
    Some(evidence["edits"].as_array()?.iter().map(|e| (field(e, "kind"), field(e, "expected"), field(e, "actual"))).collect())
}
/// A take rejected for exactly the same wrong words as an earlier take of the same sentence. Takes are made with
/// different seeds, so the voice's own faults (cut, skipped, repeated words) differ between them; the same words heard
/// the same way twice are how the recognizer writes what was said. 31 Oct to 4 Nov: of 12 sentences sent to the lighter
/// voice, every one was heard alike on all three takes. The take is accepted at once (no third take, no switch) when it
/// is complete, repeats nothing, and its edits are at most `keep_limit` words heard as other words or added, none a
/// negation, number, unit, ordinal or opposite (`meaning_changed`). A dropped word is never agreed: skipping words is
/// how the voice fails. `earlier` holds the sentence's rejected takes so far.
pub fn accept_agreed_take(evidence: &mut Value, earlier: &[Value]) -> bool {
    let complete = evidence["last_word"] == true || evidence["last_misheard"] == true;
    let words = evidence["expected_words"].as_u64().unwrap_or(0) as usize;
    let Some(edits) = edit_set(evidence) else { return false };
    let plain = |w: &str| w.is_empty() || w.chars().all(|c| c.is_alphabetic() || c == '\'');
    let clean = evidence["accepted"] == false
        && complete
        && evidence["unexpected_repeat"] == false
        && evidence["protected_edit"] == false
        && !edits.is_empty()
        && edits.len() <= keep_limit(words)
        && edits.iter().all(|(kind, expected, actual)| {
            plain(expected)
                && plain(actual)
                && match kind.as_str() {
                    "substitution" => !meaning_changed(&json!(expected), &json!(actual)) && heard_alike(expected, actual),
                    // Only a short function word heard twice: an added content word was said.
                    "insertion" => matches!(actual.as_str(), "to" | "a" | "an" | "the" | "and" | "of" | "in" | "it" | "is" | "so" | "as"),
                    _ => false,
                }
        });
    if !clean || !earlier.iter().any(|e| edit_set(e).as_ref() == Some(&edits)) {
        return false;
    }
    evidence["accepted"] = true.into();
    let agreed = json!({"kind":"agreed","edits":evidence["edits"].clone()});
    if let Some(spellings) = evidence["spellings"].as_array_mut() {
        spellings.push(agreed);
    }
    true
}
#[cfg(test)]
mod tests {
    /// Night 1122, 21 Nov 19:20 (the archive's `sentence_coverage` records, whole): the "$20" the recognizer writes
    /// for a bare "twenty" was never what rejected the take. The two rejected takes said "per hour" once too often;
    /// the third, "$20" and all, was accepted.
    #[test]
    fn a_dollar_sign_the_recognizer_adds_passes_and_an_added_per_hour_is_still_rejected() {
        let written = "The first report only scratched the surface finding OpenTrain paying around twenty to a hundred dollars an hour depending on the app Matrices at twenty Turing recruiting for usage datasets and an Upwork gig paying a hundred dollars per macOS recording.";
        let start = "The first report only scratched the surface, finding OpenTrain paying around $20 to $100 an hour, depending on the app, matrices at $20, Turing recruiting for usage datasets, and an Upwork gig";
        let right = check(written, &format!("{start}. paying $100 per macOS recording."));
        assert_eq!(right["accepted"], true, "{right}");
        let wrong = check(written, &format!("{start} paying $100 per hour. per macOS recording."));
        assert_eq!(wrong["accepted"], false, "{wrong}");
        assert_eq!(wrong["protected_edit"], true, "{wrong}");
    }

    use super::*;
    #[test]
    fn a_lone_word_misheard_on_two_takes_is_the_recognizer() {
        let mut earlier = Vec::new();
        let mut first = check("My guess is the new ack playback path.", "My guess is the new AC playback path.");
        assert_eq!(first["accepted"], false);
        assert!(!accept_repeated_lone_word(&mut first, &mut earlier), "one take is not enough");
        let mut second = check("My guess is the new ack playback path.", "My guess is the new act playback path.");
        assert!(accept_repeated_lone_word(&mut second, &mut earlier));
        assert_eq!(second["accepted"], true);
        assert!(second["spellings"].as_array().unwrap().iter().any(|s| s["kind"] == "repeated"), "{second}");
        // "queued" heard "cued" is one sound (`SAME_SPEECH`, night 1027): the first take passes.
        assert_eq!(check("Your note is queued for tonight.", "Your note is cued for tonight.")["accepted"], true);
    }
    #[test]
    fn repeated_lone_word_never_hides_other_faults() {
        let repeated = |expected: &str, heard: &str| {
            let mut earlier = Vec::new();
            let mut v = check(expected, heard);
            accept_repeated_lone_word(&mut v, &mut earlier);
            let mut v = check(expected, heard);
            accept_repeated_lone_word(&mut v, &mut earlier)
        };
        // Two faults, a dropped word, a changed negation or number, a cut last word, an unrelated word.
        assert!(!repeated("The ack clips still wait for tonight.", "The act clip still waits for tonight."));
        assert!(!repeated("The ack clips still wait for tonight.", "The clips still wait for tonight."));
        assert!(!repeated("Qwen3 TTS is ready.", "Qwen3 TTS is not ready."));
        assert!(!repeated("It costs 20 dollars.", "It costs 30 dollars."));
        assert!(!repeated("Mistakes stay visible like calm delay for comm delay.", "Mistakes stay visible like calm delay for comm day."));
        assert!(!repeated("The plan is ready for you.", "The plan is ready the you."));
        // Sound-alikes that change the meaning (review, 22 Oct).
        assert!(!repeated("Start the worker now please.", "Stop the worker now please."));
        assert!(!repeated("It goes with the build tonight.", "It goes without the build tonight."));
        assert!(!repeated("The review is on Tuesday this week.", "The review is on Thursday this week."));
        assert!(!repeated("Leave the light on for me.", "Leave the light off for me."));
        // Tonight's misses are still kept.
        for (expected, heard) in [("Ack say something to me and stop.", "Axe say something to me and stop."),
            ("The ack clips still wait for tonight.", "The at clips still wait for tonight.")] {
            assert!(repeated(expected, heard), "{expected} / {heard}");
        }
        // "wait" heard "weight" is a listed homophone since 4 Nov: accepted on the first take, no repeat needed.
        let v = check("Letting the short acknowledgement skip that wait would help.", "Letting the short acknowledgement skip that weight would help.");
        assert_eq!(v["accepted"], true, "{v}");
        // Different words on the two takes are not a repeat.
        let mut earlier = Vec::new();
        let mut v = check("The worker finished the task.", "The walker finished the task.");
        accept_repeated_lone_word(&mut v, &mut earlier);
        let mut v = check("The worker finished the task.", "The worker finished the tusk.");
        assert!(!accept_repeated_lone_word(&mut v, &mut earlier));
    }
    #[test]
    fn final_word_is_required_even_when_most_words_match() {
        let text = "The worker finished the archive checks and all of the new transcript samples matched the expected output.";
        assert_eq!(
            check(text, &text.replace(" output.", "."))["accepted"],
            false
        );
        assert_eq!(check(text, text)["accepted"], true);
    }
    #[test]
    fn enough_ordered_words_and_duplicate_counts_are_required() {
        assert_eq!(
            check(
                "The worker checked the archive and saved the notes.",
                "notes"
            )["accepted"],
            false
        );
        // One dropped "the" is not a missing word (20 Oct: "The backup is …" heard as "Backup is …"); a dropped
        // content word or a second dropped article is.
        assert_eq!(
            check(
                "The worker checked the archive and saved the notes.",
                "The worker checked the archive and saved notes."
            )["accepted"],
            true
        );
        for heard in ["The worker checked the archive and the notes.", "Worker checked the archive and saved notes."] {
            assert_eq!(check("The worker checked the archive and saved the notes.", heard)["accepted"], false, "{heard}");
        }
        assert_eq!(check("go go go go home", "go home")["accepted"], false);
    }
    #[test]
    fn rejects_new_repeated_runs_but_preserves_repetitions_in_the_text() {
        let r = check("The archive is ready.", "The archive the archive is ready.");
        assert_eq!(r["accepted"], false);
        assert_eq!(r["unexpected_repeat"], true);
        assert_eq!(r["insertions"], 2);
        assert_eq!(
            check(
                "The archive the archive is ready.",
                "The archive the archive is ready."
            )["accepted"],
            true
        );
    }
    #[test]
    fn immediate_word_repeats_require_the_same_aligned_duplicate_in_the_text() {
        let text="The worker will carefully check every part of this recording before moving all of the completed notes into the archive.";
        let r = check(text, &text.replacen("The ", "The the ", 1));
        assert_eq!(r["wer"], 0.05);
        assert_eq!(r["immediate_repeat"], true);
        assert_eq!(r["accepted"], false);
        assert_eq!(
            check("I had had enough.", "I had had enough.")["accepted"],
            true
        );
        assert_eq!(
            check("The the worker is ready.", "The the worker is ready.")["accepted"],
            true
        );
        let r = check(
            "The the worker will check the archive.",
            "The worker will check the the archive.",
        );
        assert_eq!(r["immediate_repeat"], true);
        assert_eq!(r["accepted"], false);
    }
    #[test]
    fn negations_and_numbers_are_protected_even_at_low_word_error_rate() {
        let text = "I will not delete the archive until you approve this change.";
        let r = check(
            text,
            "I will delete the archive until you approve this change.",
        );
        assert_eq!(r["accepted"], false);
        assert_eq!(r["protected_edit"], true);
        assert_eq!(r["deletions"], 1);
        for word in [
            "not",
            "no",
            "never",
            "don't",
            "can't",
            "won't",
            "nie",
            "nigdy",
            "13",
            "thirteen",
            "first",
            "dwieście",
        ] {
            let text=format!("The worker will {word} carefully check every part of this recording before moving all of the completed notes into the archive.");
            for actual in [
                text.replace(&format!(" {word} "), " "),
                text.replace(&format!(" {word} "), " maybe "),
            ] {
                let r = check(&text, &actual);
                assert_eq!(r["accepted"], false, "{word}: {r}");
                assert_eq!(r["protected_edit"], true, "{word}: {r}");
            }
        }
        assert_eq!(
            check("I don't delete files.", "I do not delete files.")["accepted"],
            true
        );
        assert_eq!(
            check("I can't delete files.", "I cannot delete files.")["accepted"],
            true
        );
    }
    #[test]
    fn small_noise_tolerance_never_allows_meaningful_omissions_or_substitutions() {
        let text="The worker will carefully check every part of this recording before moving all of the completed notes into the archive.";
        let harmless = text.replacen("The ", "", 1);
        let r = check(text, &harmless);
        assert_eq!(r["accepted"], true);
        assert_eq!(r["deletions"], 1);
        for actual in [
            text.replace("check ", ""),
            text.replace("check ", "delete "),
            text.replace("check ", "check not "),
        ] {
            assert_eq!(check(text, &actual)["accepted"], false);
        }
    }
    /// The recognizer's transcripts of correctly spoken Jarvis takes that rejected all three attempts on 18–19 Oct and
    /// switched the user's reply to the lighter voice (archive `drama3` sentence_coverage records), plus one that cost a
    /// retry. Each is the same speech written another way.
    #[test]
    fn other_spellings_of_the_same_speech_are_accepted() {
        for (expected, heard) in [
            ("Worth retrying after the rebuild opening an app then circling something a question card a pull down and fast reading.",
             "Worth retrying after the rebuild. Opening an app, then circling something, a question card, a pulldown, and fast reading."),
            ("A circle around Opus 5.", "A circle around Opus V."),
            ("I circled the failed turn at 13 51.", "I circled the failed turn at 1351."),
            ("Mobius found Heimdall using about 38 cores mostly ten speaker comparison processes.",
             "Mobius found Heimdall using about 38 cores, mostly 10 speaker comparison processors."),
            ("Mobius found Heimdall using about 38 cores mostly ten speaker comparison processes.",
             "Mobius found Heimdal using about 38 cores, mostly 10-speaker comparison processors."),
            ("Things I'd file today the repeated Mobius notices bulky JSON results and replies missing from completion notices.",
             "Things I'd file today, the repeated Mobius notice, bulky JSON results and replies missing from completion notices."),
            ("Each icon is one call and the Agent window lists every one.", "Each icon is one call, and the agent window lists everyone."),
            ("Open the pulldown menu.", "Open the pull down menu."),
            ("A circle around Opus 5.5 in my window.", "A circle around Opus 5.5 in my window."),
        ] {
            let r = check(expected, heard);
            assert_eq!(r["accepted"], true, "{expected} / {heard}: {r}");
            assert_eq!(r["wer"], 0.0, "{r}");
            assert!(!r["spellings"].as_array().unwrap().is_empty() || words(expected) == words(heard), "{r}");
        }
    }
    #[test]
    fn other_spellings_never_hide_a_missing_changed_or_cut_word() {
        for (expected, heard) in [
            // A half of a compound is missing, not joined.
            ("Open the pull down menu.", "Open the pull menu."),
            // The final word is cut: a near spelling of the last word is a truncation, not a spelling.
            ("Mobius found ten speaker comparison processes.", "Mobius found ten speaker comparison process."),
            // A different word with the same start.
            ("The worker will check every part of the archive before moving the notes.", "The worker will chop every part of the archive before moving the notes."),
            // Numbers stay exact: another numeral, a Roman numeral of another value, a joined number that differs.
            ("A circle around Opus 5.", "A circle around Opus X."),
            ("A circle around Opus 5.", "A circle around Opus 6."),
            ("I circled the failed turn at 13 51.", "I circled the failed turn at 1352."),
            // Negations stay exact.
            ("I will not delete the archive until you approve this change.", "I will delete the archive until you approve this change."),
            // An inflected protected word is not a spelling.
            ("This is the thirteenth archive check of the night.", "This is the thirteen archive check of the night."),
        ] {
            let r = check(expected, heard);
            assert_eq!(r["accepted"], false, "{expected} / {heard}: {r}");
        }
        assert!(!near("check", "chop") && !near("is", "in") && !near("notes", "note") && near("notices", "notice"));
        assert!(!near("first", "firsts") && !near("13th", "13"));
        assert_eq!((roman("v"), roman("iv"), roman("xii"), roman("iiii"), roman("vx"), roman("mix")), (Some(5), Some(4), Some(12), None, None, None));
    }
    /// 19 Oct 18:14–18:42 on the installed 80ca44e (archive `drama3` sentence_coverage records): each pair rejected all
    /// three correct Jarvis takes and the lighter voice said the sentence; "1,000" cost a retry.
    #[test]
    fn sound_alike_words_and_long_compounds_of_19_oct_are_accepted() {
        for (expected, heard) in [
            ("Splash lacks MTP for this model and vllm metal turns the cache off while drafting.",
             "Splash lacks MTP for this model, and VLLM Metal turns the cash off while drafting."),
            ("Any engine that can't keep the cache on while drafting is marked as failing.",
             "Any engine that can't keep the cash on while drafting is marked as failing."),
            ("The top bar shows the Mac's GPU and memory load plus tokens used today.",
             "The top bar shows the max GPU and memory load plus tokens used today."),
            ("It also has to confirm or refute your bet on DFlash2 and keep the reply short.",
             "It also has to confirm or refute your bet on D Flash 2 and keep the reply short."),
            ("The one thing I held back is deleting OneForAll since that can't be undone.",
             "The one thing I held back is deleting one for all, since that can't be undone."),
            ("It will delete OneForAll's weights build files and caches and archive the code notes and results.",
             "It will delete one for all's weights build files and caches and archive the code notes and results."),
            ("The ones that look good are built like Linear a Vercel dashboard or Apple's widget grid.",
             "The ones that look good are built like Linear Aversel dashboard or Apple's widget grid."),
            ("The ones that look good are built like Linear a Vercel dashboard or Apple's widget grid.",
             "The ones that look good are built like linear avercell dashboard, or Apple's widget grid."),
            ("It will test giving the decider the last 200 400 800 and 1000 characters to see which length wakes me correctly.",
             "It will test giving the decider the last 200, 400, 800 and 1,000 characters to see which length wakes me correctly."),
            ("I checked the site.", "I checked the sight."),
        ] {
            let r = check(expected, heard);
            assert_eq!(r["accepted"], true, "{expected} / {heard}: {r}");
            assert_eq!(r["wer"], 0.0, "{r}");
        }
        assert_eq!(sound("cache"), sound("cash"));
        assert_eq!(sound("mac's"), sound("max"));
        assert_eq!(sound("vercel"), sound("versal"));
        assert_eq!(words("1,000 and 12,500,000 but 1,00 and 1,0000"), ["1000", "and", "12500000", "but", "1", "00", "and", "1", "0000"]);
    }
    /// Sounding alike never hides a different word, a number or a negation, and a compound must be the same letters.
    #[test]
    fn sound_alike_and_compounds_never_hide_a_changed_word() {
        for (expected, heard) in [
            // A different vowel is a different word.
            ("The card is on the table now.", "The cord is on the table now."),
            ("I will accept the change for you.", "I will except the change for you."),
            ("The worker will check every part of the archive before moving the notes.", "The worker will chalk every part of the archive before moving the notes."),
            // Kept strict on 19 Oct: the recognizer heard other words, not other spellings.
            ("I'll hear back on my own when my workers finish or when any thread is waiting on a question or approval.",
             "I'll hear back on my own when my work is finished or when any thread is waiting on a question or approval."),
            ("Want me to have a thread build it in this style?", "Want me to have a thread builder in this style."),
            // Numbers and negations are never compared by sound or joined into another value.
            ("It also has to confirm or refute your bet on DFlash2 and keep the reply short.",
             "It also has to confirm or refute your bet on D Flash 3 and keep the reply short."),
            ("There is no reason to wait for it now.", "There is know reason to wait for it now."),
            ("I will not ever delete the archive for you.", "I will never delete the archive for you."),
            ("It will test the last 1000 characters to see which length wakes me.", "It will test the last 1,001 characters to see which length wakes me."),
            // A compound with a part missing is not the compound.
            ("The one thing I held back is deleting OneForAll today.", "The one thing I held back is deleting all for today."),
        ] {
            let r = check(expected, heard);
            assert_eq!(r["accepted"], false, "{expected} / {heard}: {r}");
        }
        for (x, y) in [("no", "know"), ("not", "knot"), ("13", "thirteen"), ("bat", "but"), ("the", "them"), ("free", "freed")] {
            assert!(!sounds_alike(x, y), "{x}/{y}");
        }
        assert!(!joined(&["all".into(), "for".into(), "1".into(), "x".into(), "y".into()], "allfor1xy"), "at most four parts");
    }
    /// 20 Oct 18:35–19:20 on the installed 4b9117a (archive `drama3` sentence_coverage records): each heard take
    /// rejected all three Jarvis takes of a correctly spoken sentence (or cost retries) and moved it to the lighter
    /// voice. Each is the same speech written another way: a number in digits, a unit or currency symbol, a doubled
    /// letter, a Polish name in English spelling, a dropped "the".
    #[test]
    fn numbers_units_currency_and_names_of_20_oct_are_accepted() {
        for (expected, heard) in [
            ("The best fit is a 73 gigabyte quant on oMLX with its own multi token prediction head.",
             "The best fit is a 73GB Quanton oMLX with its own multi-token prediction head."),
            ("The best fit is a 73 gigabyte quant on oMLX with its own multi token prediction head.",
             "The best fit is a 73GB quant on oMLX with its own multi-token prediction head."),
            ("Say twenty dollars a month hosted models and agent runs included so no API keys.",
             "Say $20 a month, hosted models and agent runs included, so no API keys."),
            ("The pitch is moments like today when it researched Ornith in the background and caught the benchmaxxing on its own.",
             "The pitch is moments like today, when it researched Ornith in the background and caught the benchmaxing on its own."),
            ("Finally it builds a list of names that work as a spoken wake word with trademark and domain checks including Heimdall and Światowid.",
             "Finally, it builds a list of names that work as a spoken wake word with trademark and domain checks, including Heimdall and Schwiatovid."),
            ("The model is a small six hundred million parameter omni model fine tuned for Heimdall so it could take audio and images.",
             "The model is a small 600 million parameter Omni model, fine-tuned for Heimdal, so it could take audio and images."),
            ("The model is a small six hundred million parameter omni model fine tuned for Heimdall so it could take audio and images.",
             "The model is a small 600m parameter Omni model fine-tuned for Heimdall, so it could take audio and images."),
            ("The backup is a small Qwen model with a cleaner Apache licence.", "Backup is a small Qwen model with a cleaner Apache license."),
            // The same forms the other way round and in other amounts.
            ("It costs $20 a month.", "It costs twenty dollars a month."),
            ("Raise it to $1.5 billion.", "Raise it to one point five billion dollars."),
            ("About $20k a year.", "About twenty thousand dollars a year."),
            ("A hundred and five tests passed.", "105 tests passed."),
            ("Two hundred twenty one thousand rows.", "221,000 rows."),
            ("Opus 5.5 is faster.", "Opus five point five is faster."),
            ("Only ten percent of it.", "Only 10% of it."),
            ("Ten milliseconds is the budget.", "10 ms is the budget."),
            ("The run took 600 meters of cable.", "The run took 600m of cable."),
            ("Faktura na sześćset złotych.", "Faktura na 600 zł."),
            ("Ship v1.2 of the widget today.", "Ship v 1.2 of the widget today."),
            // 22 Oct 21:31: digit groups split by a space, as the agent writes them.
            ("That group draws about 86 000 kroner a year in benefits against 59 000 for Danes.",
             "That group draws about 86,000 krona a year in benefits against 59,000 for Danes."),
            ("Kosztuje 1 000 000 złotych.", "Kosztuje 1,000,000 złotych."),
        ] {
            let r = check(expected, heard);
            assert_eq!(r["accepted"], true, "{expected} / {heard}: {r}");
        }
        assert_eq!(words("$20"), ["20", "dollar"]);
        assert_eq!(words("$1.5 billion"), ["1", "5", "billion", "dollar"]);
        assert_eq!(words("six hundred million"), ["600", "million"]);
        assert_eq!(words("600m 73GB 20k 122B"), ["600", "m", "73", "gigabyte", "20000", "122", "billion"]);
        assert_eq!(words("a hundred and five, twenty one thousand"), ["105", "21000"]);
        assert_eq!(words("v1.2 and 1.2.3"), ["v1", "2", "and", "1", "2", "3"]);
        assert_eq!(words("86 000, 86\u{a0}000, 86\u{202f}000 and 1 000 000"), ["86000", "86000", "86000", "and", "1000000"]);
        assert_eq!(words("In 2026 100 people came, 5 0001 and 12 34."), ["in", "2026", "100", "people", "came", "5", "0001", "and", "12", "34"]);
        // Letter-digit names stay whole, and abbreviations count only after a number.
        assert_eq!(words("M5 DFlash2 the 21st plan B ms"), ["m5", "dflash2", "the", "21st", "plan", "b", "ms"]);
        assert_eq!(sound("benchmaxxing"), sound("benchmaxing"));
        assert_eq!(sound("licence"), sound("license"));
    }
    /// The new spellings never hide a changed amount, a dropped or swapped unit, a different word or a cut name.
    #[test]
    fn numbers_units_currency_and_names_still_catch_real_failures() {
        for (expected, heard) in [
            ("Say twenty dollars a month for hosted models.", "Say $30 a month for hosted models."),
            ("Say twenty dollars a month for hosted models.", "Say twenty a month for hosted models."),
            ("Say twenty dollars a month for hosted models.", "Say €20 a month for hosted models."),
            ("The best fit is a 73 gigabyte quant on oMLX.", "The best fit is a 73MB quant on oMLX."),
            ("The best fit is a 73 gigabyte quant on oMLX.", "The best fit is a 37GB quant on oMLX."),
            ("The best fit is a 73 gigabyte quant on oMLX.", "The best fit is a 73 quant on oMLX."),
            ("The model is a small six hundred million parameter model.", "The model is a small 600 billion parameter model."),
            ("The model is a small six hundred million parameter model.", "The model is a small 60 million parameter model."),
            ("The model is a small six hundred million parameter model.", "The model is a small 6 million parameter model."),
            ("Two hundred rows are left in the table.", "200,000 rows are left in the table."),
            ("They draw about 86 000 kroner a year.", "They draw about 86 kroner a year."),
            ("They draw about 86 000 kroner a year.", "They draw about 68,000 kroner a year."),
            ("Opus 5.5 is faster than the last one.", "Opus 5 is faster than the last one."),
            ("Only ten percent of it was used.", "Only 10 of it was used."),
            // A cut or different name.
            ("The names include Heimdall and Światowid.", "The names include Heimdall and Schwiat."),
            ("The names include Heimdall and Światowid.", "The names include Heimdall and Sweden."),
            // One content word missing, or two articles, is not a dropped "the".
            ("The backup is a small Qwen model with a cleaner Apache licence.", "The backup is a Qwen model with a cleaner Apache licence."),
            ("The backup is a small Qwen model with a cleaner Apache licence.", "Backup is small Qwen model with a cleaner Apache licence."),
        ] {
            let r = check(expected, heard);
            assert_eq!(r["accepted"], false, "{expected} / {heard}: {r}");
        }
        // A foreign match needs a letter outside English in the expected word: plain English stays exact.
        assert!(foreign_alike("światowid", "schwiatovid") && !foreign_alike("received", "relieved") && !foreign_alike("światowid", "swiat"));
    }
    #[test]
    fn punctuation_case_apostrophes_and_numbers_are_shared() {
        assert_eq!(
            check("It's ready User.", "IT’S READY, USER!")["accepted"],
            true
        );
        assert_eq!(words("twenty eight"), words("28"));
        let expected =
            "Faktura jest do dwudziestego ósmego października czyli masz jeszcze trzynaście dni.";
        assert_eq!(
            check(
                expected,
                "Faktura jest do 28 października, czyli masz jeszcze 13 dni."
            )["accepted"],
            true
        );
        assert_eq!(check("Around eleven.", "Around 11.")["accepted"], true);
        assert_eq!(check("Wait a second.", "Wait a two.")["accepted"], false);
    }
}

/// Rejections from `heimdall.log` ("Jarvis take rejected by the word check", 20–21 Oct), each as the expected sentence
/// and the transcript the recognizer heard. The log keeps only the differing words, so the expected sentence is
/// rebuilt from those differences and the heard text; where the log showed a single heard line it is that line.
#[cfg(test)]
mod night_log_tests {
    use super::*;

    /// Same speech written another way: the recognizer's choice, not Jarvis's. Each must pass.
    const FALSE_ALARMS: &[(&str, &str)] = &[
        // Homophones: "U" for "you", "eye" for "I", "it's" and "shore" and "Shaw" for names and words.
        ("So Heimdall could ship Drama 3 as an optional download, with a voice you design.",
         "So Heimdall could ship Drama 3 as an optional download, with a voice U design."),
        ("Dragging no longer opens or closes them, and only a click or I can open one and it stays open.",
         "Dragging no longer opens or closes them, and only a click or eye can open one and it stays open."),
        ("It will not be a problem, I think.", "It will not be a problem, eye think."),
        ("Ask the team to see the sea.", "Ask the team to sea the see."),
        // Contractions: a dropped or added clitic, and "I've" heard "I have" or "I".
        ("We could try designing that voice tonight, and you'd judge it by ear.",
         "We could try designing that voice tonight, and you judge it by ear."),
        ("I've added this to the prototype and it'll log why it switched each time.",
         "I've added this to the prototype and it'll log why it's switched each time."),
        ("I'd combine that with simpler clues.", "I combine that with simpler clues."),
        ("It'll try the most natural-sounding ones like Qwen 3 TTS, Orpheus, Sesame Dia, Vibe Voice, and Index TTS2, each with its best voice.",
         "It will try the most natural-sounding ones like Qwen 3 TTS, Orpheus, Sesame Dia, Vibe Voice, and Index TTS2, each with its best voice."),
        ("I've also had the rule removed from my instructions.", "I have also had the rule removed from my instructions."),
        ("I've filed a bug note about it.", "I filed a bug note about it."),
        ("I've told the prototype thread to keep that possible for later.",
         "I have told the prototype thread to keep that possible for later."),
        // Names heard in another spelling: "Shure" as "Shaw" or "shore", "Franquen" as "Franken", "vLLM" as "Valm",
        // "Aiden" as "Aden".
        ("The Shure MV7i was switched off, and AirPods Pro are now your main mic.",
         "The Shaw MV7i was switched off, and AirPods Pro are now your main mic."),
        ("It picked the Shure as the main mic and dropped the AirPods mic by itself, so your line was written only once.",
         "It picked the shore as the main mic and dropped the AirPods mic by itself, so your line was written only once."),
        ("Franquen and Virio fit the local AI story best.", "Franken and Virio fit the local AI story best."),
        ("Franquen was never on GitHub.", "Franken was never on GitHub."),
        ("One leftover the Quendrafter Franquen used is still in your model cache, about three and a half gigabytes.",
         "One leftover the Quendrafter Franken used is still in your model cache about 3.5 gigabytes."),
        ("oMLX came second, and vLLM Metal was far behind because it refuses the drafter on this model.",
         "oMLX came second, and Valm Metal was far behind because it refuses the drafter on this model."),
        ("The top one is Qwen3 TTS 1.7B. Try the Aiden voice and the designed voice.",
         "The top one is Qwen 3TTS 1.7B. Try the Aden voice and the designed voice."),
        ("Finally it builds a list of names that work as a spoken wake word with trademark and domain checks, including Heimdall and Światowid.",
         "Finally, it builds a list of names that work as a spoken wake word with trademark and domain checks, including Heimdall and Schwiatovich."),
        // Foreign currency in English spelling.
        ("It pays the best 20 to 28,000 złoty a month, and it's remote or hybrid.",
         "It pays the best 20 to 28,000 zwati a month, and it's remote or hybrid."),
        // Web addresses: "dot" said, written as a bare dot.
        ("Its dot ai and dot app domains are free, and the search found no conflicts.",
         "Its .ai and .app domains are free, and the search found no conflicts."),
        // Duplicated or merged words: "DFlash" heard as "D Flash", a plural written singular, a unit said once for a list.
        ("DFlash 2 versus MTP never got tested because these weights have no MTP head.",
         "Dflash 2 vs MTP never got tested because these weights have no MTP head."),
        ("Clipboard copy something, and a pill offers to translate, summarize or save it.",
         "Clipboard copies something, and a pill offers to translate, summarize or save it."),
        ("It suggests a free local version, plus paid plans at twelve and twenty five dollars a month.",
         "It suggests a free local version, plus paid plans at $12 and $25 a month."),
        ("The spend is nineteen dollars sixty five, which matches your twenty.",
         "The spend is $19.65, which matches your $20."),
        ("False wakes cost only one dollar thirty six, about seven percent.",
         "False wakes cost only $1.36, about 7%."),
        // Words the earlier nights already covered (kept as regressions).
        ("The best fit is a 73 gigabyte quant on oMLX with its own multi token prediction head.",
         "The best fit is a 73GB Quanton oMLX with its own multi-token prediction head."),
        ("Say twenty dollars a month hosted models and agent runs included so no API keys.",
         "Say $20 a month, hosted models and agent runs included, so no API keys."),
        ("The pitch is moments like today when it researched Ornith in the background and caught the benchmaxxing on its own.",
         "The pitch is moments like today, when it researched Ornith in the background and caught the benchmaxing on its own."),
        ("The model is a small six hundred million parameter Omni model fine tuned for Heimdall so it could take audio and images.",
         "The model is a small 600 million parameter Omni model, fine-tuned for Heimdal, so it could take audio and images."),
        ("The backup is a small Qwen model with a cleaner Apache licence.", "Backup is a small Qwen model with a cleaner Apache license."),
        ("Everything else on the page is real output from your app Flux Corgi with its cutout and depth map, a voiceline, music and translation.",
         "Everything else on the page is real output from your app Flux Corgi with its cutout and depth map, voiceline, music and translation."),
    ];

    /// Real garbling the check must keep rejecting: a wrong word, a dropped or cut word, a changed negation, extra speech,
    /// an empty transcript.
    const REAL_FAILURES: &[(&str, &str)] = &[
        ("Ornith is a fine-tune of Qwen 3.5 122B, with about 10 billion parameters active per token.",
         "Ornith is a fine-tune of Quim 3.5122b, with about 10 billion parameters active per token."),
        ("All the benchmarks so far are the maker own.", "All the benchmarks so far are the maker zone."),
        ("The work itself as the output.", "The work itself as the outcome."),
        ("Should I start a thread to find Mobius name candidates with trademark and domain checks?",
         "Should I start a thread to find Mobius name candidates with trademark and domain check?"),
        ("I combine that with simpler clues.",
         "I combine that with simpler clues. Is the Mac locked or idle? Which device your AirPods are connected to, and whether the phone is on the same Wi-Fi."),
        ("Dragging no longer opens or closes them, and only a click can open one.",
         "Dragging opens or closes them, and only a click can open one."),
        ("The top one is Qwen3 TTS 1.7B.", "The top one is Qwen 3TTS 1.7B. Try the Aden voice and the designed voice."),
        ("The top one is Qwen3 TTS 1.7B.", "The top one is QA drafter 1.7B."),
        ("Franquen and Virio fit the local AI story best.", "Franquen and Virio fit the local AI story best. It is none of your business."),
        ("Franquen and Virio fit the local AI story best.", ""),
        ("Say twenty dollars a month for hosted models.", "Say twenty a month for hosted models."),
        ("Say twenty dollars a month for hosted models.", "Say €20 a month for hosted models."),
        ("I'll delete the archive.", "I delete the archive."),
        ("I'll delete the archive.", "I'll keep the archive."),
        ("It's a plan.", "It is no plan."),
        ("The card is on the table now.", "The cord is on the table now."),
        ("Thank you for the help.", "Thank your for the help."),
        ("Qwen3 TTS is ready.", "Qwen3 TTS is not ready."),
    ];

    fn verdict(expected: &str, heard: &str) -> Value {
        check(expected, heard)
    }

    #[test]
    fn log_false_alarms_now_pass() {
        let failing: Vec<String> = FALSE_ALARMS
            .iter()
            .filter(|(expected, heard)| verdict(expected, heard)["accepted"] != true)
            .map(|(expected, heard)| format!("{expected} / {heard}: {}", verdict(expected, heard)))
            .collect();
        assert!(failing.is_empty(), "still rejected:\n{}", failing.join("\n"));
    }

    #[test]
    fn log_real_garbling_still_fails() {
        let passing: Vec<String> = REAL_FAILURES
            .iter()
            .filter(|(expected, heard)| verdict(expected, heard)["accepted"] != false)
            .map(|(expected, heard)| format!("{expected} / {heard}"))
            .collect();
        assert!(passing.is_empty(), "accepted garbling:\n{}", passing.join("\n"));
    }

    #[test]
    fn spellings_are_named_in_the_evidence() {
        let r = verdict("I've told the Shure team.", "I have told the Shaw team.");
        let kinds: Vec<&str> = r["spellings"].as_array().unwrap().iter().map(|s| s["kind"].as_str().unwrap()).collect();
        assert!(kinds.contains(&"split") && kinds.contains(&"name"), "{r}");
    }
    /// Night 8 Nov log sweep, finding 5: accent-only pairs from `heimdall.log` 6–7 Nov ("café→cafe" 36 rejections,
    /// "patisserie→pâtisserie" 1), each a correct take rejected.
    #[test]
    fn the_7_nov_accent_only_spellings_pass() {
        for (expected, heard) in [
            (
                "The physical side is much slower, cooking, care, repairs, cleaning, and hospitality like the café, because AI still needs robots to touch the real world.",
                "The physical side is much slower, cooking, care, repairs, cleaning, and hospitality like the cafe, because AI still needs robots to touch the real world.",
            ),
            (
                "A good site for a café, mechanic or clinic in a few days for 2,000 to 5,000 is a sale the owner understands without any AI explanation.",
                "A good site for a cafe mechanic or clinic in a few days for 2,000 to 5,000 is a sale the owner understands without any AI explanation.",
            ),
            ("The cafés in the park open at eight.", "The cafes in the park open at eight."),
            ("It runs a patisserie and an event catering arm.", "It runs a pâtisserie and an event catering arm."),
            ("She took the train to Łódź on Friday.", "She took the train to Lodz on Friday."),
        ] {
            let r = verdict(expected, heard);
            assert_eq!(r["accepted"], true, "{expected} / {heard}: {r}");
            let kinds: Vec<&str> = r["spellings"].as_array().unwrap().iter().map(|s| s["kind"].as_str().unwrap()).collect();
            assert!(kinds.contains(&"accent"), "{r}");
        }
        assert!(!accent_alike("cafe", "cafe") && !accent_alike("cafe", "safe"));
    }
    #[test]
    fn accents_never_hide_a_changed_word() {
        for (expected, heard) in [
            ("Meet me at the café at noon.", "Meet me at the cave at noon."),
            ("Meet me at the café at noon.", "Meet me at the cafe at moon."),
            ("The résumé is ready.", "The resume is not ready."),
            ("She took the train to Łódź on Friday.", "She took the train to Lots on Friday."),
        ] {
            assert_eq!(verdict(expected, heard)["accepted"], false, "{expected} / {heard}");
        }
    }
    /// 23–24 Oct night (`heimdall.log`): each was heard alike on every take and switched the sentence to the lighter
    /// voice.
    #[test]
    fn the_24_oct_recognizer_spellings_pass() {
        for (expected, heard) in [
            ("Scores rose about three points a decade during the twentieth century, so whoever renorms the test decides who's in.",
                "Scores rose about three points a decade during the 20th century, so whoever renorms the test decides who's in."),
            ("It was the twenty first time.", "It was the 21st time."),
            ("The worker will also find out why Control Command M often fails.", "The worker will also find out why Ctrl Command-M often fails."),
            ("Pick on the card whether the switch should hide those too when it's off.", "Pick on the card whether the switch should hide those two when it's off."),
            ("GitHub Sponsors and X subscriptions also pay into Stripe.", "GitHub sponsors and ex-subscriptions also pay into Stripe."),
            ("The Clip tool gets a real test on the music video you watched at 00 40, so we'll know it works.",
                "The Clip tool gets a real test on the music video you watched at 0040, so we'll know it works."),
        ] {
            assert_eq!(check(expected, heard)["accepted"], true, "{expected} / {heard}: {}", check(expected, heard));
        }
    }
    /// Bug note 2026-11-17T14-48-55 (14:48, the reply the user was screen-recording): the second sentence went to the
    /// lighter voice after three takes heard "version 7's" for "version seven's"; the first, with "the 7th" and "the
    /// 15th", passes however the recognizer writes its ordinals. Both stay on Jarvis.
    #[test]
    fn the_17_nov_ordinals_and_numbers_stay_on_jarvis() {
        let first = "Well spotted: that page is a snapshot from the 7th and still shows version six; version seven went on trial on the 15th.";
        let second = "I've asked the training worker to bring the page up to date with version seven's measured numbers.";
        for (expected, heard) in [
            (first, "Well spotted, that page is a snapshot from the 7th and still shows version 6. Version 7 went on trial on the 15th."),
            (first, "Well spotted, that page is a snapshot from the seventh and still shows version six. Version seven went on trial on the fifteenth."),
            (second, "I've asked the training worker to bring the page up to date with version 7's measured numbers."),
            (second, "I've asked the training worker to bring the page up to date with version seven's measured numbers."),
            ("Version 7's numbers are in.", "Version seven's numbers are in."),
            ("The twenty first's report is late.", "The 21st's report is late."),
        ] {
            assert_eq!(spoken_check(expected, heard)["accepted"], true, "{expected} / {heard}: {}", spoken_check(expected, heard));
        }
        // A different number is still caught.
        for (expected, heard) in [
            (second, "I've asked the training worker to bring the page up to date with version 6's measured numbers."),
            (first, "Well spotted, that page is a snapshot from the 17th and still shows version 6. Version 7 went on trial on the 15th."),
        ] {
            assert_eq!(spoken_check(expected, heard)["accepted"], false, "{expected} / {heard}");
        }
        assert_eq!(words("seven's 7's it's"), ["7", "'s", "7", "'s", "it's"]);
    }
    #[test]
    fn the_24_oct_spellings_still_catch_real_failures() {
        for (expected, heard) in [
            ("During the twentieth century scores rose.", "During the 19th century scores rose."),
            ("It was the twenty first time.", "It was the 20th time."),
            ("Hide those too when it's off.", "Hide those three when it's off."),
            ("Watched at 00 40 today.", "Watched at 40 today."),
            ("Press Control Command M now.", "Press Command M now."),
        ] {
            assert_eq!(check(expected, heard)["accepted"], false, "{expected} / {heard}");
        }
    }
    /// The check as the app runs it: on the sentence as the voice is given it (`drama3::normalize`).
    fn spoken_check(written: &str, heard: &str) -> Value {
        let said = crate::drama3::normalize(written);
        check(&said, heard)
    }
    /// 23–24 Oct (`heimdall.log`): symbols, units and spellings that rejected correct takes. Each must pass.
    #[test]
    fn the_24_oct_symbol_takes_pass() {
        for (written, heard) in [
            // 12:19: "40%" was stripped before the check, so the heard "percent" was an added word on all three takes.
            ("That covers the freeze fix, the shortcuts, dragging files onto the notch, the voice fallback, the taste ledger, the new acknowledgement lines, and background jobs that now cost about 40% less.",
                "That covers the freeze fix, the shortcuts dragging files onto the notch, the voice fallback, the taste ledger, the new acknowledgement lines and background jobs that now cost about 40 percent less."),
            ("Background jobs now cost about 40% less.", "Background jobs now cost about 40% less."),
            ("It's right 85% of the time against 81%, it catches 76% of your real requests against 68%, and it doesn't add any false sends.",
                "It's right, 85% of the time, against 81%, it catches 76% of your real requests against 68%, and it doesn't add any false sends."),
            // 03:23 and 23 Oct 01:25: the recognizer's "$" on an amount said once ("dollar a" twice) read as a repeat.
            ("That's about 650 dollars a day, or nearly 20,000 a month.", "That's about $650 a day, or nearly $20,000 a month."),
            ("Opus now about 11 dollars 50 a day, roughly 345 a month.", "Opus now about $11.50 a day, roughly $345 a month."),
            // 03:17 and 03:37: the thousands now reach the voice as one number.
            ("Your 200-dollar plan covers what would cost about 18,500 dollars a month at Anthropic's list prices.",
                "Your $200 plan covers what would cost about $18,500 a month at Anthropics list prices."),
            ("The answer: keep me on Opus, and you'd pay about 3,100 dollars a month.", "The answer, keep me on Opus, and you'd pay about $3,100 a month."),
            // 03:30: "twentieth" heard "20th" (since fixed), kept as a regression.
            ("The actual fix is also in: correct takes were being rejected over spellings like twentieth and 20th.",
                "The actual fix is also in. Correct takes were being rejected over spellings like 20th and 20th."),
            // British spelling heard American, and homophones heard alike on two takes.
            ("Three times today Jarvis kept his own take instead of switching, on words like past and judgement.",
                "Three times today Jarvis kept his own take instead of switching on words like past and judgment."),
            ("In a blind judgement Haiku came first with the right move on 95% of steps against 75% for Opus.",
                "In a blind judgment haiku came first with the right move on 95% of steps against 75% for Opus."),
            ("A worker is rewriting the acknowledgements, crisp and decisive.", "A worker is rewriting the acknowledgments, crisp and decisive."),
            ("The centre of the colour wheel.", "The center of the color wheel."),
            ("Everything from yesterday merged, passed the full test suite and installed cleanly at eight.",
                "Everything from yesterday merged past the full test suite and installed cleanly at 8."),
            ("On the plain yes or no, it's better.", "On the plane yes or no, it's better."),
            // The other symbols, as the recognizer writes them or in words.
            ("It runs at 1920x1080 and 4x faster.", "It runs at 1920 by 1080 and four times faster."),
            ("It runs at 1920x1080 and 4x faster.", "It runs at 1920x1080 and 4x faster."),
            ("Salt & pepper, at 20°C.", "Salt and pepper at 20 degrees Celsius."),
            ("Salt & pepper, at 20°C.", "Salt & pepper, at 20°C."),
            ("It holds 20k rows for €5 and costs 20 zł.", "It holds 20,000 rows for 5 euros and costs 20 złoty."),
            ("It holds 20k rows for €5.", "It holds 20K rows for €5."),
            ("C++ is #1.", "C plus plus is number one."),
            // Review 24 Oct: a word after "°", one degree, magnitudes, a symbol after its amount, Polish symbols.
            ("Turn 90° to the left.", "Turn 90 degrees to the left."),
            ("It is 1°C outside.", "It is one degree Celsius outside."),
            ("It is 1°C outside.", "It is 1°C outside."),
            ("It raised $5B and $5m.", "It raised 5 billion dollars and $5 million."),
            ("It costs 20€ a month.", "It costs 20 euros a month."),
            ("Kosztuje 40% mniej, czyli 22 $ i 5 zł.", "Kosztuje 40% mniej, czyli 22 dolary i 5 złotych."),
            ("Kosztuje 40% mniej, czyli 22 $ i 5 zł.", "Kosztuje 40 procent mniej, czyli $22 i 5 zł."),
            ("Ekran 2 x 3 jest 4x szybszy.", "Ekran 2 na 3 jest 4 razy szybszy."),
            ("We travelled and cancelled it.", "We traveled and canceled it."),
            ("Zebrał $2k i 2M zł.", "Zebrał 2 tysiące dolarów i 2 miliony złotych."),
            ("Zebrał $2k i 2M zł.", "Zebrał $2,000 i 2 mln zł."),
            ("Flights to Kraków are 40% cheaper.", "Flights to Kraków are 40 percent cheaper."),
        ] {
            let v = spoken_check(written, heard);
            assert_eq!(v["accepted"], true, "{written} / {heard}: {v}");
        }
    }
    /// The same sentences garbled: a dropped or added word, a changed number or unit, a flipped negation.
    #[test]
    fn the_24_oct_symbol_takes_still_catch_real_failures() {
        for (written, heard) in [
            ("Background jobs now cost about 40% less.", "Background jobs now cost about 40 less."),
            ("Background jobs now cost about 40% less.", "Background jobs now cost about 14% less."),
            ("Background jobs now cost about 40% less.", "Background jobs now cost about 40 percent percent less."),
            ("Background jobs now cost about 40% less.", "Background jobs now cost about $40 less."),
            ("Jobs do not cost 40% less.", "Jobs do cost 40% less."),
            // 12:20, first take: two of the four percents unsaid.
            ("It's right 85% of the time against 81%, it catches 76% of your real requests against 68%, and it doesn't add any false sends.",
                "It's right, 85 of the time, against 81, it catches 76% of your real requests against 68%, and it doesn't add any false sends."),
            // 03:17 and 03:37 as heard: a different amount.
            ("Your 200-dollar plan covers what would cost about 18,500 dollars a month at Anthropic's list prices.",
                "Your $200 plan covers what would cost about $1,8,500 a month at Anthropics list prices."),
            ("The answer: keep me on Opus, and you'd pay about 3,100 dollars a month.", "The answer, keep me on Opus, and you'd pay about $300-100 a month."),
            ("That's about 650 dollars a day, or nearly 20,000 a month.", "That's about $650 a day, or nearly $20,000 a month a month."),
            ("That's about 650 dollars a day, or nearly 20,000 a month.", "That's about 650 euros a day, or nearly 20,000 a month."),
            ("Salt & pepper, at 20°C.", "Salt and pepper at 20 degrees Fahrenheit."),
            ("Salt & pepper, at 20°C.", "Salt and pepper at 20."),
            ("It holds 20k rows.", "It holds 20 rows."),
            ("It runs 4x faster now.", "It runs 40 times faster now."),
        ] {
            let v = spoken_check(written, heard);
            assert_eq!(v["accepted"], false, "{written} / {heard}: {v}");
            assert_eq!(keepable(&v), None, "{written} / {heard}: kept {v}");
        }
        // Another word, not another spelling (`keepable` may still keep one such word after the last retry).
        assert_eq!(spoken_check("A blind judgement came first.", "A blind judge came first.")["accepted"], false);
        assert_eq!(spoken_check("Paint the centre wall.", "Paint the cent wall.")["accepted"], false);
        // The doubled "l" rule needs an unstressed "e" ("stalled" heard "staled" is matched by sound, `sounds_alike`).
        assert!(!regional("stalled", "staled") && regional("travelled", "traveled") && regional("judgement", "judgment"));
        // A Polish decimal comma stays a decimal: "0,125" is never 125.
        assert_eq!(spoken_check("Wynik to 0,125 sekundy.", "Wynik to 125 sekundy.")["accepted"], false);
        assert_eq!(spoken_check("It raised $5B.", "It raised 5 million dollars.")["accepted"], false);
        assert_eq!(spoken_check("Kosztuje 22 $ dzisiaj.", "Kosztuje 22 euro dzisiaj.")["accepted"], false);
    }
    #[test]
    fn a_take_misheard_but_complete_is_kept_after_the_last_retry() {
        let keep = |expected: &str, heard: &str| keepable(&check(expected, heard));
        // 23 Oct: a name, a Polish phrase, a name heard another way.
        assert_eq!(keep("The Baltic Slavs also had a dedicated war god Jarovit.", "The Baltic Slavs also had a dedicated war god Yarovit."), Some(1));
        assert!(keep("He's also very Polish the four faced Zbruch idol in Kraków is popularly called Światowid.",
            "He's also very Polish. The four faced Zabruk idol in Krakov is popularly called Shwiatovid.").is_some());
        assert!(keep("Listen through and tell me which lines and deliveries you like and whether to drop Robi się.",
            "Listen through and tell me which lines and deliveries you like and whether to drop Roby's share.").is_some());
        // Never kept: a cut end, a repeat, too many wrong words, a dropped negation, a changed number or opposite.
        assert_eq!(keep("It's crowded and there's a metal band called Týr.", "It's crowded and there's a metal band called"), None);
        assert_eq!(keep("The plan is ready for you now.", "The plan is ready ready for you now."), None);
        assert_eq!(keep("Nothing gets deleted until that review passes and you press done.", "Nothing gets deleted until that review passes."), None);
        assert_eq!(keep("Videos and folders I get the path.", "Videos and folders."), None);
        assert_eq!(keep("The build is not ready for tonight.", "The build is ready for tonight."), None);
        assert_eq!(keep("It costs twenty dollars today.", "It costs thirty dollars today."), None);
        assert_eq!(keep("Start the worker now please.", "Stop the worker now please."), None);
        assert_eq!(keep("Big red words here.", "Pig red birds here."), None, "short sentences keep one wrong word");
    }
    #[test]
    fn a_meaning_word_a_dropped_word_or_a_cut_end_is_never_kept() {
        let keep = |expected: &str, heard: &str| keepable(&check(expected, heard));
        // A changed number, negation or opposite, even heard alike on every take (review 24 Oct: the voice misreads a
        // number the same way each time).
        assert_eq!(keep("It costs fifteen dollars today.", "It costs fifty dollars today."), None);
        assert_eq!(keep("The build is not ready for tonight.", "The build is now ready for tonight."), None);
        assert_eq!(keep("Start the worker now please.", "Stop the worker now please."), None);
        // A dropped or added plain word.
        assert_eq!(keep("Delete the cache files now.", "Delete the files now."), None);
        assert_eq!(keep("Delete the old cache files now and then.", "Delete the old cache files now and again then."), None);
        // A cut last word heard as a stub or a noise word.
        assert_eq!(keep("Pick one and press done.", "Pick one and press the."), None);
        assert_eq!(keep("The war god was called Jarovit.", "The war god was called Ja."), None);
        // A verifier error carries no edits and is never kept.
        assert_eq!(keepable(&json!({"accepted":false,"reason":"live recognizer unavailable"})), None);
    }
}
#[cfg(test)]
mod night_1027_tests {
    use super::*;
    /// The written sentence through the speech contract (`drama3::normalize`), as the live check gets it.
    fn spoken(written: &str, heard: &str) -> Value {
        check(&crate::drama3::normalize(written), heard)
    }

    /// Takes rejected 25-26 Oct (`lab/word-check-1027/takes.jsonl`) that were the recognizer's spelling: each must pass.
    #[test]
    fn logged_false_rejections_pass() {
        let failing: Vec<String> = [
            // Repeat check on raw heard words: "Claude Code" heard "clawed code" twice (all three takes).
            ("Claude Code with a proxy model is the riskiest option, because Anthropic's own docs say they don't support Claude Code with other models.",
             "Clawed code with a proxy model is the riskiest option because Anthropic's own docs say they don't support clawed code with other models."),
            // Numbers.
            ("It's two and a half thousand 3D objects, things like server racks, robot arms and forklifts.", "It's 2,500 3D objects, things like server racks, robot arms and forklifts."),
            ("Haiku rewriting a two-and-a-half-thousand-word skill just reshuffles words.", "Haiku rewriting a 2.500-word skill just reshuffles words."),
            ("Your new picks favoured four-bit four to one, with one tie.", "Your new picks favoured 4-bit 4-1 with one tie."),
            ("Full precision won one and one was a tie.", "Full precision 1-1 and 1 was a tie."),
            ("The Omni models are full multimodal models, closer to GPT-4o.", "The Omni models are full multimodal models, closer to GPT-4.0."),
            // Short stems with an ending, mid-sentence.
            ("Arsenal: the Launch at Login fix, the twelve dropped models and the install.", "Arsenal the launch at login fixed the 12 dropped models and the install."),
            ("You can filter by kind, such as speech, screen or text, and open any hit in full.", "You can filter by kinds such as speech screen or text and open any hit in full."),
            ("That's a big part of why it hit swap.", "That's a big part of why it hits swap."),
            // Names and jargon by sound.
            ("The research now also covers which abliterated versions are trustworthy.", "The research now also covers which obliterated versions are trustworthy."),
            ("That judge ran as Luna, not Sol, because your Codex doesn't offer Sol yet.", "That judge ran as lunar not soul because your Codex doesn't offer soul yet."),
            ("Both labs are on it as whole labs, Qwen and Nanbeige, so we check their pages.", "Both labs are on it as whole labs Qwen and Nambège, so we check their pages."),
            ("It caught the benchmaxxing on its own today.", "It caught the benchmarking on its own today."),
            // Sound-alikes and homophones.
            ("I've queued it for tonight's night pass.", "I've cued it for tonight's night pass."),
            ("It also doesn't speak Polish, and there's no Mac route; it's built for CUDA servers.", "It also doesn't speak Polish, and there's no Mac root, it's built for CUDA servers."),
            ("Arsenal needs your OK before it runs the model's own code.", "Arsenal needs your okay before it runs the model's own code."),
            // Two words heard as one.
            ("I kept two that are in use: the main Heimdall build from this afternoon.", "I kept two that are in use, the Mainheimdahl build from this afternoon."),
            // "6 ch" is spoken "6 channel"; a web address keeps its "dot".
            ("That's your call, and the rule is simple: a 5.1 or \"6 ch\" track, or your Blu-ray.", "That's your call, and the rule is simple, a 5.1 or 6 channel track or your Blu-ray."),
            ("Usage from X.com counts against the same pool.", "Usage from X dot com counts against the same pool."),
            ("Usage from X.com counts against the same pool.", "Usage from X.com counts against the same pool."),
        ]
        .iter()
        .filter(|(w, h)| spoken(w, h)["accepted"] != true)
        .map(|(w, h)| format!("{w} / {h}: {}", spoken(w, h)))
        .collect();
        assert!(failing.is_empty(), "still rejected:\n{}", failing.join("\n"));
    }

    /// The real voice faults of 20-27 Oct (dropped tails and quoted questions, wrong numbers) and what the new rules
    /// must not hide: each stays rejected.
    #[test]
    fn logged_real_faults_and_near_misses_stay_rejected() {
        let passing: Vec<String> = [
            ("Delegated work now defaults to your Anthropic subscription; I'm still on Codex.", "Delegated work now defaults to your Anthropic subscription."),
            ("If you'd like to try it, open the settings and you press Done.", "If you'd like to try it, open the settings."),
            ("Your 200-dollar plan covers what would cost about 18,500 dollars a month.", "Your $200 plan covers what would cost about $1,8,500 a month."),
            ("The worker had decided it couldn't be done.", "The worker decided it couldn't be done."),
            // A cut word, a changed short word, a changed number, a negation, a real repeat.
            ("Paint the centre wall.", "Paint the cent wall."),
            ("The card is on the table now.", "The cord is on the table now."),
            ("Thank you for the help.", "Thank your for the help."),
            ("Your new picks favoured four-bit four to one.", "Your new picks favoured 4-bit 4-2."),
            ("It's two and a half thousand objects.", "It's 2,000 objects."),
            ("A lint script fails it if there is no alt text.", "A lint script fails it if there is know alt text."),
            ("Claude Code is the riskiest option.", "Clawed code is the riskiest Clawed code is the riskiest option."),
            // The last word heard shorter is a cut tail, even with an ending rule.
            ("I've sent the breakdown to the fix task and it is fixed.", "I've sent the breakdown to the fix task and it is fix."),
            // Two words heard as one never hides a dropped content word.
            ("The free fix is to turn so no window is behind you.", "The fix is to turn so no window is behind you."),
            // At most `misheard_limit` misheard words: four in a short sentence is garbling.
            ("Queue the leaner build route.", "Cue the liener bill root."),
        ]
        .iter()
        .filter(|(w, h)| spoken(w, h)["accepted"] != false)
        .map(|(w, h)| format!("{w} / {h}: {}", spoken(w, h)))
        .collect();
        assert!(passing.is_empty(), "accepted:\n{}", passing.join("\n"));
    }

    /// Review of night 1027: an opposite, a number joined across "to" and a final word one letter short each passed.
    #[test]
    fn opposites_ranges_and_short_final_words_stay_rejected() {
        let names = HashSet::new();
        for (x, y) in [("available", "unavailable"), ("important", "unimportant"), ("expected", "unexpected"), ("active", "inactive"), ("regular", "irregular"), ("possible", "impossible")] {
            assert!(!misheard(x, y, &names), "{x}/{y}");
            assert!(!misheard(y, x, &names), "{y}/{x}");
        }
        assert!(misheard("abliterated", "obliterated", &names), "a vowel start still passes");
        let passing: Vec<String> = [
            ("The build is available on the Mac now.", "The build is unavailable on the Mac now."),
            ("That was an important change for us.", "That was an unimportant change for us."),
            ("The new worker is active on the queue.", "The new worker is inactive on the queue."),
            ("Your new picks favoured four to one.", "Your new picks favoured 41."),
            ("The shop opens nine to five today.", "The shop opens 95 today."),
            ("I've moved the two smaller models.", "I've moved the two smaller model."),
            ("I fixed the two failing tests.", "I fixed the two failing test."),
            ("The worker flipped both bits.", "The worker flipped both bit."),
        ]
        .iter()
        .filter(|(w, h)| spoken(w, h)["accepted"] != false)
        .map(|(w, h)| format!("{w} / {h}: {}", spoken(w, h)))
        .collect();
        assert!(passing.is_empty(), "accepted:\n{}", passing.join("\n"));
        // A range still passes however it is written.
        for heard in ["Your new picks favoured 4-1.", "Your new picks favoured 4 to 1.", "Your new picks favoured 4–1.", "Your new picks favoured 4 1."] {
            assert_eq!(spoken("Your new picks favoured four to one.", heard)["accepted"], true, "{heard}");
        }
        assert_eq!(spoken("The score was 4-1 at the end.", "The score was four to one at the end.")["accepted"], true);
        // A tie heard without its "to" is no repeat, and a dropped number around a range is one deletion.
        assert_eq!(spoken("It ended two to two.", "It ended 2 2.")["accepted"], true);
        assert_eq!(spoken("It ended two to two.", "It ended 2-2.")["accepted"], true);
        assert_eq!(check("4-1, what a game.", "1, what a game.")["deletions"], 1);
        assert_eq!(spoken("I've moved the two smaller models.", "I've moved the two smaller modules.")["accepted"], true, "not shorter");
        // A huge number with "thousand" or "and a half thousand" saturates instead of overflowing.
        words("99999999999999999999 thousand");
        words("18446744073709551615 and a half thousand");
        words("18446744073709551615 thousand");
    }

    #[test]
    fn a_web_address_and_a_channel_count_are_one_sentence_and_spoken_whole() {
        assert_eq!(crate::drama3::sentences("Usage from X.com counts. It is 5 a.m. now."), ["Usage from X.com counts.", "It is 5 a.m.", "now."]);
        assert_eq!(crate::drama3::sentences("Version 1.2.3 shipped. Wait.5 is odd."), ["Version 1.2.3 shipped.", "Wait.", "5 is odd."]);
        assert_eq!(crate::drama3::normalize("Look for \"6 ch\" or AAC 2ch."), "Look for 6 channel or AAC 2 channel.");
        assert_eq!(crate::drama3::normalize("Szukaj ścieżki 6 ch."), "Szukaj ścieżki 6 ch.", "Polish text keeps its letters");
    }
}
/// 31 Oct to 4 Nov (`heimdall.log`): the 12 sentences the word check sent to the lighter voice, each heard alike on
/// every take. Expected text is the plain text the voices were given (from the fallback line).
#[cfg(test)]
mod night_1104_tests {
    use super::*;

    #[test]
    fn the_logged_fallbacks_now_pass() {
        for (expected, heard) in [
            ("Save As and a full model add haven't been tested yet.", "Save as and a full model ad haven't been tested yet."),
            ("The public list is now about 77 models and the add a model kit ships inside the app.",
                "The public list is now about 77 models and the Adder model kit ships inside the app."),
            ("Meta's DINOv3 encoder comes under Meta's own licence which bars military and warfare uses and has to be passed along with any distribution.",
                "Meta's Dyno V3 encoder comes under Meta's own license which bars military and warfare uses and has to be passed along with any distribution."),
            ("One thing you can do is request access for SAM 3.1 SAM Audio and the DINOv3 model behind TRELLIS.",
                "One thing you can do is request access for SAM 3.1 SAM audio and the Dyno V3 model behind Trellis."),
            ("At list prices it's roughly 19 to 42 thousand dollars a month.", "At list prices it's roughly $19,000 to $42,000 a month."),
            ("The battery is at 86 percent with about three and three quarter hours left.", "The battery is at 86% with about 3 3 quarter hours left."),
            ("When it's done it gets a beauty climb aimed at 8.5 too.", "When it's done, it gets a beauty climb aimed at 8.52."),
            ("Something like a calm dry refined British butler voice mid forties.", "Something like a calm, dry, refined British butler voice, mid 40s."),
            ("Build one of them a simple tool a parts lookup a quote helper or an inbox auto reply and charge a hundred to three hundred dollars.",
                "Build one of them a simple tool, a parts lookup, a quote helper, or an inbox auto-reply, and charge $100 to $300."),
            ("I wrote a hundred to three hundred dollars and it heard back the first half.", "I wrote $100 to $300 and it heard back the first half."),
            ("It will place your 70 billion a month on a scale.", "It will place your $70 billion a month on a scale."),
            ("It costs 19 to 42 million dollars.", "It costs $19 million to $42 million."),
        ] {
            assert_eq!(check(expected, heard)["accepted"], true, "{expected} / {heard}: {}", check(expected, heard));
        }
    }

    /// The exact 4 Nov fallbacks the night brief named: 02:15:52 ("+to" on all three takes) and 02:29:49.
    #[test]
    fn the_exact_plus_to_fallbacks_of_4_nov_pass() {
        for (expected, heard) in [
            ("Build one of them a simple tool a parts lookup a quote helper or an inbox auto reply and charge a hundred to three hundred dollars.",
                "Build one of them a simple tool, a parts lookup, a quote helper, or an inbox auto reply, and charge $100 to $300."),
            ("I wrote a hundred to three hundred dollars it heard back 100 dollars to decided a word was missing and rejected the take three times.",
                "I wrote $100 to $300, it heard back $100 to decided a word was missing, and rejected the take three times."),
            ("I wrote a hundred to three hundred dollars it heard back 100 dollars to decided a word was missing and rejected the take three times.",
                "I wrote $100 to $300, it heard back $100, to decided a word was missing, and rejected the take three times."),
            ("I wrote a hundred to three hundred dollars it heard back 100 dollars to decided a word was missing and rejected the take three times.",
                "I wrote $100 to $300, it herd back $100 to decided a word was missing and rejected the take three times."),
        ] {
            assert_eq!(check(expected, heard)["accepted"], true, "{expected} / {heard}: {}", check(expected, heard));
        }
    }

    /// 31 Oct to 4 Nov, the other rejections (each cost Jarvis one or two retries before a take was kept), with the
    /// expected text rebuilt from what was heard and the wrong words the log names.
    #[test]
    fn the_logged_retries_of_homophones_and_soft_names_pass() {
        for (expected, heard) in [
            ("In a test on a copy grouping those writes cut the run from 23.7 seconds to 2.9 and the worst wait from over 4 seconds to 41 milliseconds.",
                "In a test on a copy grouping those writes cut the run from 23.7 seconds to 2.9, and the worst weight from over 4 seconds to 41 milliseconds."),
            ("I've filed it again with the cause which looks like the subthread hanging one level deeper than the fix expected.",
                "I've filed it again with the cores, which looks like the subthread hanging one level deeper than the fix expected."),
            ("The private alternative is Tavily for search plus Jina for reading with two accounts.",
                "The private alternative is Tavali for search plus Gina for reading with two accounts."),
            ("If privacy is what's bothering you the cleaner option is Tavily plus Jina or Brave for search which says it doesn't train on your queries.",
                "If privacy is what's bothering you, the cleaner option is Tavali plus Gena or Brave for search, which says it doesn't train on your queries."),
        ] {
            assert_eq!(check(expected, heard)["accepted"], true, "{expected} / {heard}: {}", check(expected, heard));
        }
        // Still caught: a hard "g" in a name, a soft "g" on a plain word (names only), words that only look alike.
        for (expected, heard) in [
            ("Ask Gary for the reading.", "Ask Jary for the reading."),
            ("Keep the gentle tone for the reply.", "Keep the jentle tone for the reply."),
            ("Wait for the build.", "Weigh for the build."),
            ("The cause is known.", "The course is known."),
            ("It heard nothing back.", "It had nothing back."),
        ] {
            assert_eq!(check(expected, heard)["accepted"], false, "{expected} / {heard}: {}", check(expected, heard));
        }
    }

    #[test]
    fn the_new_spellings_still_catch_wrong_numbers_and_names() {
        for (expected, heard) in [
            ("It's roughly 19 to 42 thousand dollars a month.", "It's roughly $19,000 to $45,000 a month."),
            ("Charge a hundred to three hundred dollars.", "Charge $100 to $400."),
            ("Charge a hundred to three hundred dollars.", "Charge $100 to 300 euros."),
            ("Aimed at 8.5 too.", "Aimed at 8.53."),
            ("A voice in its mid forties.", "A voice in its mid 50s."),
            ("Meta's DINOv3 encoder is ready.", "Meta's Dyno V2 encoder is ready."),
            ("Meta's DINOv3 encoder is ready.", "Meta's Rhino V3 encoder is ready."),
            ("About three and three quarter hours left.", "About 3 4 quarter hours left."),
            ("A full model add is next.", "A full model had is next."),
        ] {
            assert_eq!(check(expected, heard)["accepted"], false, "{expected} / {heard}");
        }
    }

    fn rejected(expected: &str, heard: &str) -> Value {
        let r = check(expected, heard);
        assert_eq!(r["accepted"], false, "{expected} / {heard}");
        r
    }

    #[test]
    fn a_take_heard_alike_twice_is_accepted_at_the_second_take() {
        // 4 Nov 01:41: "in Downloads" heard "and downloads" on all three takes.
        let (expected, heard) = ("The page and Angel's copy in Downloads get updated when it finishes.",
            "The page and Angel's copy and downloads get updated when it finishes.");
        let first = rejected(expected, heard);
        let mut second = rejected(expected, heard);
        assert!(!accept_agreed_take(&mut first.clone(), &[]), "one take alone is not agreement");
        assert!(accept_agreed_take(&mut second, &[first.clone()]));
        assert_eq!(second["accepted"], true);
        assert!(second["spellings"].as_array().unwrap().iter().any(|s| s["kind"] == "agreed"), "{second}");
        // Heard differently on the two takes: no agreement.
        let other = rejected(expected, "The page and Angel's copy on downloads get updated when it finishes.");
        assert!(!accept_agreed_take(&mut other.clone(), &[first]));
    }

    #[test]
    fn agreement_never_keeps_a_dropped_word_a_changed_number_or_an_opposite() {
        for (expected, heard) in [
            ("Delete the old cache files now.", "Delete the old files now."),
            ("It costs fifteen dollars today.", "It costs fifty dollars today."),
            ("The build is not ready for tonight.", "The build is now ready for tonight."),
            ("Start the worker now please.", "Stop the worker now please."),
            ("Put it in the folder please.", "Put it on the folder please."),
            ("The plan is ready for you now.", "The plan is ready ready for you now."),
            ("Pick one and press done.", "Pick one and press the."),
            // Review 4 Nov: words that do not sound alike were said that way.
            ("The tests passed on the first run.", "The tests failed on the first run."),
            ("The switch is disabled for now.", "The switch is enabled for now."),
            ("Unlock the screen when you are back.", "Lock the screen when you are back."),
            ("Run it before the build tonight.", "Run it for the build tonight."),
            ("Delete the old cache files now.", "Delete the old cache backup files now."),
        ] {
            let first = check(expected, heard);
            let mut second = first.clone();
            assert!(!accept_agreed_take(&mut second, &[first]), "{expected} / {heard}");
        }
    }

    #[test]
    fn too_is_a_digit_only_after_a_number() {
        assert_eq!(check("Set the timer to 15 minutes.", "Set the timer 215 minutes.")["accepted"], false);
        assert_eq!(check("It costs 25 dollars a month.", "It costs to 5 dollars a month.")["accepted"], false);
    }
    #[test]
    fn a_contrast_word_heard_as_a_plain_word_may_be_kept_after_the_retries() {
        let r = check("The page and Angel's copy in Downloads get updated when it finishes.", "The page and Angel's copy and downloads get updated when it finishes.");
        assert_eq!(keepable(&r), Some(1));
        assert_eq!(keepable(&check("Put it in the folder please.", "Put it on the folder please.")), None);
    }
}

/// The 8-9 Nov voice-drop sweep (night 1110, Assistant/Research/night-pass-2026-11-10/voice-drops.md): takes the word
/// check rejected on every attempt, so the sentence went to the lighter voice, though Jarvis said it.
#[cfg(test)]
mod sweep_1110_tests {
    use super::*;

    #[test]
    fn a_day_of_the_month_is_the_same_said_as_an_ordinal() {
        // 8 Nov 06:00 and 9 Nov 13:05, all three takes each.
        assert_eq!(check("It closes on 1 December.", "It closes on 1st December.")["accepted"], true);
        assert_eq!(check("On November 1st usage meters jumped overnight.", "On November 1, usage meters jumped overnight.")["accepted"], true);
        assert_eq!(check("It closes on 1 December.", "It closes on the first of December.")["accepted"], true);
        // Still a number: another day fails, and an ordinal away from a month stays an ordinal.
        assert_eq!(check("It closes on 1 December.", "It closes on 2nd December.")["accepted"], false);
        assert_eq!(check("It came 1st in the test run.", "It came 1 in the test run.")["accepted"], false);
    }

    #[test]
    fn a_handle_heard_as_its_parts_is_the_name() {
        // 9 Nov 12:14 (three takes), 13:02 (three), 13:22 (two of three), 11:58 (three).
        for (expected, heard) in [
            ("MayaNoSkillSon is the light elf building in the open.", "Maya No Skilson is the light elf building in the open."),
            ("MayaNoSkillSon is the light elf building in the open.", "Maya No Skillzen is the light elf building in the open."),
            ("MayaNoSkillSon is the light elf building in the open.", "Maya no skillzon is the light elf building in the open."),
            ("The card asks whether to upload the white one to MayaNoSkillSon and the black one to SkillfulMaya.",
                "The card asks whether to upload the white one to Maya No Skilson and the black one to Skillful Maya."),
            ("MayaNoSkillSon has the cleaned up white astronauts still with the blue check, and SkillfulMaya has the black twin.",
                "Maya no skills and has the cleaned up white astronauts still with the blue check, and skillful Maya has the black twin."),
            ("All without Maya or NoSkillSon in them.", "All without Maya or no Skillsun in them."),
        ] {
            assert_eq!(check(expected, heard)["accepted"], true, "{expected} / {heard}: {}", check(expected, heard));
        }
        // Not a name in the text: plain words heard as other words still fail, and a name is no licence to drop words.
        assert_eq!(check("Maya is not skilled at this.", "Maya is no skilled at this.")["accepted"], false);
        assert_eq!(check("MayaNoSkillSon is the light elf building in the open.", "Maya is the light elf building in the open.")["accepted"], false);
        assert_eq!(check("MayaNoSkillSon is the light elf building in the open.", "Maya No Killer is the light elf building in the open.")["accepted"], false);
    }

    #[test]
    fn a_digit_standing_for_a_letter_is_said_as_the_letter() {
        // 8 Nov 05:45: "Solv3R" said "solver", heard "solver's" and "Solva".
        assert_eq!(check("One catch, Solv3R's weights are non-commercial only.", "One catch, solver's weights are non-commercial only.")["accepted"], true);
        assert_eq!(check("Solv3R and CoLa3D are the two worth adding to Arsenal.", "Solva and Cola 3D are the two worth adding to Arsenal.")["accepted"], true);
        // Said as a digit, it is not the name; nor is a letters-and-digits name with a unit-like tail.
        assert_eq!(check("The solver is Solv3R.", "The solver is solve 3.")["accepted"], false);
        assert!(!leet_alike("cola3d", "colaed"));
        assert!(!leet_alike("dinov3", "dinove"));
        assert!(!leet_alike("solv3r", "solve"));
        assert!(!leet_alike("solv3r", "sulver"));
    }
    /// Night 10–11 Nov voice-drop sweep, rows 12 and 14–17: every take of a "GiB" sentence heard "gigabytes" (or "GB")
    /// and five sentences went to the lighter voice. The logged sentences and transcripts, 10 Nov 19:01–19:10.
    #[test]
    fn binary_units_are_heard_as_gigabytes() {
        for (expected, heard) in [
            ("It's the closest to BF16 of everything that fits with a measured divergence of 0.0084 and it leaves about 13 GiB after a 250000 token cache.",
             "It's the closest to BF16 of everything that fits, with a measured divergence of 0.0084, and it leaves about 13 gigabytes after a 250,000 token cache."),
            ("It's the closest to BF16 of everything that fits with a measured divergence of 0.0084 and it leaves about 13 GiB after a 250000 token cache.",
             "It's the closest to BF16 of everything, that fits with a measured divergence of 0.0084, and it leaves about 13GB after a 250,000 token cache."),
            ("The 2 bit to 4 bit files fit with 13 to 65 GiB to spare.", "The 2-bit to 4-bit files fit with 13 to 65 gigabytes to spare."),
            ("With 250000 tokens cached about 13 GiB is left.", "With 250,000 tokens cached, about 13 gigabytes is left."),
            ("The step down if you want more room is Unsloth's IQ4 XS with about 30 GiB left.", "The step down, if you want more room, is Unsloth's IQ4XS with about 30 gigabytes left."),
            ("The step down if you want more room is Unsloth's IQ4 XS with about 30 GiB left.", "The step down if you want more room is Unsloth's IQ4XS with about 30GB left."),
            ("Splash keeps its cache at 8 bit which costs about 13 kilobytes per token for this model or roughly 3 GiB per 250000 tokens.",
             "Splash keeps its cash at 8-bit, which costs about 13 kilobytes per token for this model, or roughly 3 GB per 250,000 tokens."),
            ("It needs 512MiB and 2 TiB.", "It needs 512 megabytes and 2 terabytes."),
        ] {
            let v = check(expected, heard);
            assert_eq!(v["accepted"], true, "{expected} / {heard}: {v}");
            // As the voices now say it (`drama3::spell_symbols`).
            let said = crate::drama3::normalize(expected);
            assert!(!said.contains("GiB"), "{said}");
            let v = check(&said, heard);
            assert_eq!(v["accepted"], true, "{said} / {heard}: {v}");
        }
        // A wrong amount or unit is still a fault: row 15's first takes said 25,000 for 250,000.
        for (expected, heard) in [
            ("With 250000 tokens cached about 13 GiB is left.", "With 25,000 tokens cached, about 13 gigabytes is left."),
            ("With 250000 tokens cached about 13 GiB is left.", "With 250,000 tokens cached, about 13 megabytes is left."),
            ("With 250000 tokens cached about 13 GiB is left.", "With 250,000 tokens cached, about 13 is left."),
            ("With 250000 tokens cached about 13 GiB is left.", "With 250,000 tokens cached, about 31 gigabytes is left."),
        ] {
            assert_eq!(check(expected, heard)["accepted"], false, "{heard}");
        }
        // "gib" is a unit only after a number.
        assert_eq!(words("a gib of 3 GiB"), ["a", "gib", "of", "3", "gigabyte"]);
    }
    /// Night 10–11 Nov sweep, rows 7 and 8 (10 Nov 09:52 and 09:54): Polish numbers in other cases, written in digits by
    /// the recognizer, sent two sentences to the lighter voice.
    #[test]
    fn polish_numbers_in_every_case_are_their_value() {
        let v = check(
            "Pierwsze pytanie opisz w pięciu do dziesięciu zdaniach osiągnięcie z którego jesteś najbardziej dumny.",
            "Pierwsze pytanie opisz w 5 do 10 zdaniach osiągnięcie, z którego jesteś najbardziej dumny.",
        );
        assert_eq!(v["accepted"], true, "{v}");
        let expected = "To co dyktowałeś przepadło od sto dwudziestej sekundy więc powtórz proszę tę część na razie w krótszych kawałkach.";
        let v = check(expected, "To co dyktowałeś przepadło od 120 sekundy, więc powtórz proszę tę część na razie w krótszych kawałkach.");
        assert_eq!(v["accepted"], true, "{v}");
        // The logged takes now fail only on their real faults ("co" heard "czy", "to" dropped), never on the number.
        let v = check(expected, "Czy kodyktowałeś przepadło od 120 sekundy, więc powtórz proszę tę część na razie w krótszych kawałkach.");
        assert_eq!(v["accepted"], false);
        assert!(!v["edits"].to_string().contains("120") && !v["edits"].to_string().contains("dwudziest"), "{v}");
        // Cardinals and ordinals in their cases, alone and in compounds.
        for (said, value) in [
            ("pięciu", "5"), ("pięcioma", "5"), ("dwóch", "2"), ("dwiema", "2"), ("trzema", "3"), ("czterech", "4"),
            ("ośmiu", "8"), ("jedenastu", "11"), ("piętnastoma", "15"), ("dwudziestu", "20"), ("trzydziestu", "30"),
            ("pięćdziesięciu", "50"), ("dziewięćdziesięciu", "90"), ("jednej", "1"),
            ("piąty", "5"), ("piątej", "5"), ("trzeciej", "3"), ("trzecią", "3"), ("drugiego", "2"), ("drugim", "2"),
            ("ósmej", "8"), ("dziesiątym", "10"), ("dwunastej", "12"), ("dwudziestej", "20"), ("czterdziestym", "40"),
            ("sześćdziesiątej", "60"),
            ("sto dwudziestej", "120"), ("dwudziestego pierwszego", "21"), ("trzydziestej piątej", "35"), ("od stu", "od 100"),
            ("pięciuset", "500"), ("dwustu pięćdziesięciu", "250"), ("setnej", "100"), ("dwusetny", "200"),
            ("dwudziestu pięciu tysięcy", "25000"),
        ] {
            assert_eq!(words(said).join(" "), value, "{said}");
        }
        // Words that only look like a number stay words: the weekdays, "dozens".
        for word in ["piątek", "czwartek", "dziesiątki", "drugstore", "stuff", "setting"] {
            assert_eq!(words(word), [word], "{word}");
        }
        // A wrong number is still a fault.
        for heard in ["Opisz w 6 do 10 zdaniach.", "Opisz w 5 do 12 zdaniach.", "Opisz w 5 zdaniach."] {
            assert_eq!(check("Opisz w pięciu do dziesięciu zdaniach.", heard)["accepted"], false, "{heard}");
        }
        assert_eq!(check("Od sto dwudziestej sekundy.", "Od 20 sekundy.")["accepted"], false);
        assert_eq!(check("Od sto dwudziestej sekundy.", "Od 100 20 sekundy.")["accepted"], false);
    }
    /// Night 10–11 Nov sweep, rows 11 and 13: a term heard merged or split. "Queue time" heard "QTime" (10 Nov 17:00)
    /// and "ExLlamaV3" heard "XLama V3" (19:02), each on all three takes.
    #[test]
    fn a_term_heard_merged_or_split_with_its_letters_is_said() {
        for (expected, heard) in [
            ("Queue time belongs to the provider so another host could fix it.", "QTime belongs to the provider so another host could fix it."),
            ("Queue time belongs to the provider so another host could fix it.", "QTime belongs to the provider, so another host could fix it."),
            ("ExLlamaV3 is CUDA only and the one Mac app that reads EXL3 doesn't list this model's architecture.",
             "XLama V3 is CUDA only, and the one Mac app that reads ExL3 doesn't list this model's architecture."),
            ("A caution from memory which the worker will verify. ExLlama has been built around NVIDIA cards, so Mac support may be missing.",
             "A caution from memory which the worker will verify. XLlama has been built around NVIDIA cards, so Mac support may be missing."),
            // The reverse direction, and the letter on its own.
            ("The QTime value is low.", "The queue time value is low."),
            ("The queue is full.", "The Q is full."),
        ] {
            let v = check(expected, heard);
            assert_eq!(v["accepted"], true, "{expected} / {heard}: {v}");
        }
        // Real faults around them still fail: a dropped word, a changed number, another word, letters that differ.
        for (expected, heard) in [
            ("Queue time belongs to the provider.", "Time belongs to the provider."),
            ("Queue time belongs to the provider.", "Q belongs to the provider."),
            ("Queue time belongs to the provider.", "QTimer belongs to the provider."),
            ("Queue time belongs to the provider.", "Cutie belongs to the provider."),
            ("Next time belongs to the provider.", "XTime belongs to the provider."),
            ("ExLlamaV3 is CUDA only.", "XLama V4 is CUDA only."),
            ("ExLlamaV3 is CUDA only.", "Llama V3 is CUDA only."),
            ("ExLlamaV3 is CUDA only.", "XLama is CUDA only."),
            ("ExLlamaV3 is CUDA only.", "XLarma V3 is CUDA only."),
            ("We are done here today.", "Wer done here today."),
            ("You see the problem now.", "UC the problem now."),
        ] {
            let v = check(expected, heard);
            assert_eq!(v["accepted"], false, "{expected} / {heard}: {v}");
        }
    }
    /// Night 11–12 Nov sweep (11 Nov): Polish street and place names in English replies, heard in the recognizer's
    /// spellings, rejected 20 takes; one sentence went to the lighter voice at 11:32 (`polish_name_alike`).
    #[test]
    fn polish_names_heard_in_english_spellings_are_the_name() {
        for (expected, heard) in [
            ("One thing to confirm I heard the address as Hoża six.", "One thing to confirm I heard the address as Hoja 6."),
            ("The worker checks your CV files for the real one and falls back to Hoża six if it finds nothing.",
             "The worker checks your CV files for the real one and falls back to Hosher 6 if it finds nothing."),
            ("The reranker scores each ad against a specific profile so yesterday's scores for AI automation roles are useless for a clean easy job near Hoża.",
             "The re-ranker scores each ad against a specific profile, so yesterday's scores for AI automation roles are useless for a clean, easy job near HOSA."),
            ("The reranker scores each ad against a specific profile so yesterday's scores for AI automation roles are useless for a clean easy job near Hoża.",
             "The re-ranker scores each ad against a specific profile, so yesterday's scores for AI automation roles are useless for a clean, easy job near Hosha."),
            ("The ad I found is in Starołęka which is across the city from Hoża not two kilometres away.",
             "The ad I found is in Staroweka, which is across the city from Hoxha, not two kilometers away."),
            ("The ad I found is in Starołęka which is across the city from Hoża not two kilometres away.",
             "The ad I found is in Staroweka, which is across the city from Hoja, not two kilometers away."),
            ("The one on your list is a different ad in Jeżyce and it doesn't name the company at all.",
             "The one on your list is a different ad in Ježica, and it doesn't name the company at all."),
            ("The last one I mentioned was the street view check. A worker is confirming that the view faces the right building at Zacisze eight.",
             "The last one I mentioned was the street view check. A worker is confirming that the view faces the right building at Zakisha 8."),
            ("Zacisze eight and Makropol's website and register entry give the same address.",
             "Zachisha 8 and Makropol's website and register entry give the same address."),
            ("Zacisze eight and Makropol's website and register entry give the same address.",
             "Zatsusha eight and Makropol's website and register entry give the same address."),
            // "Kilometres" heard "km" (10:39, 10:48).
            ("The office is listed only as Stare Miasto about four kilometres from Hoża so a tram ride.",
             "The office is listed only as Stare Miasto, about 4 km from Hoja, so a tram ride."),
            ("The office is at Poznańska 62 in Jeżyce about two and a half kilometres from Hoża.",
             "The office is at Poznań ska 62 in Ježice, about 2.5 km from Hoża."),
            // "Fifteen hundred" heard "1,500" (10:14, all three takes; the sentence went to the lighter voice).
            ("It rescored the best fifteen hundred or so candidates for the new profile and those scores are saved too so repeating this same search will be quick.",
             "It re-scored the best 1,500 or so candidates for the new profile, and those scores are saved too, so repeating this same search will be quick."),
        ] {
            let v = check(expected, heard);
            assert_eq!(v["accepted"], true, "{expected} / {heard}: {v}");
        }
        for (said, value) in [("fifteen hundred and five", "1505"), ("twenty five hundred", "2500"), ("nine hundred", "900"), ("fifteen hundred", "1500")] {
            assert_eq!(words(said).join(" "), value, "{said}");
        }
        // A round tens word before "hundred" stays apart.
        assert_eq!(words("twenty hundred").join(" "), "20 100");
        // Still faults: the house number read in Polish, another place, a different word, a wrong distance or count.
        for (expected, heard) in [
            ("Zacisze eight and Makropol's website give the same address.", "Zachisha Osh and Makropol's website give the same address."),
            ("Zacisze eight and Makropol's website give the same address.", "Zachisha Ocean and Makropol's website give the same address."),
            ("It is near Hoża today.", "It is near Hotel today."),
            ("It is near Hoża today.", "It is near Warsaw today."),
            ("It is near Hoża today.", "It is near Hall today."),
            ("It is in Jeżyce today.", "It is in Mokotów today."),
            ("It is in Zacisze today.", "It is in Sadie today."),
            ("It is near Hoża not far.", "It is near Hoja no far."),
            ("About four kilometres from Hoża.", "About 4 miles from Hoja."),
            ("About four kilometres from Hoża.", "About 40 km from Hoja."),
            ("About four kilometres from Hoża.", "About 4 from Hoja."),
            ("The best fifteen hundred candidates.", "The best 1,000 candidates."),
            ("The best fifteen hundred candidates.", "The best 150 candidates."),
            ("The best fifteen hundred candidates.", "The best 15,000 candidates."),
            // A plain English name or word is never compared this way.
            ("The house is ready.", "The hosa is ready."),
        ] {
            let v = check(expected, heard);
            assert_eq!(v["accepted"], false, "{expected} / {heard}: {v}");
        }
    }

    /// Night 12–13 Nov sweep (12 Nov 01:07 to 18:51): the logged sentences and takes the check rejected although they
    /// said the text. Five of the seven sentences sent to the lighter voice, and seven retries of "hm" and "mm".
    #[test]
    fn sweep_1113_homophones_hums_metres_and_model_names_pass() {
        for (expected, heard) in [
            // 07:05, all three takes: "know" heard "no".
            ("Three to know.", "3 to no"),
            ("Three to know.", "Three to no."),
            // 09:23, all three takes: "4o's" heard "4.0's".
            ("By its makers' own numbers it scores close to GPT 4o's voice mode on a spoken test.",
             "By its maker's own numbers, it scores close to GPT-4.0's voice mode on a spoken test."),
            // 09:31, all three takes: "MoE" said "Moe", heard "Mo".
            ("Is it MoE?", "Is it Mo?"),
            // 09:31, all three takes: "VL 32B" heard "VL32B".
            ("The brain is the language model from Qwen3 VL 32B an ordinary dense model 64 layers.",
             "The brain is the language model from Qwen 3 VL32B, an ordinary dense model, 64 layers."),
            // 11:24, all three takes (cut before the battery, whose "percent" Jarvis added): "Mac" heard "Mach",
            // "metres" heard "meters".
            ("I just read it myself from the Mac 2885 steps today 2.2 kilometres two floors up and two down standing still right now 98 metres above sea level.",
             "I just read it myself from the Mach 2885 steps, today 2.2 kilometers, two floors up and two down, standing still right now, 98 meters above sea level."),
            // 10:26: "metres" heard "meters".
            ("Once you grant always iOS itself restarts the app whenever you move a few hundred metres even if it was fully closed.",
             "Once you grant always iOS itself restarts the app whenever you move a few hundred meters, even if it was fully closed."),
            // 09:23, 09:45 and four more: "mm-hm" heard "mm-hmm"; 14:17: "mm" heard "mmm".
            ("At every pause it decides in a single token whether you finished are still talking are just saying mm-hm or are thinking.",
             "At every pause it decides in a single token whether you finished, are still talking, are just saying, mm-hmm, or are thinking."),
            ("It should be my reflexes knowing when you've finished saying mm or one moment holding the floor.",
             "It should be my reflexes knowing when you've finished saying, mmm, or one moment, holding the floor."),
            // 17:49, two takes: "hole" heard "whole".
            ("Afterwards I give you three things what was factually wrong where the argument had a hole and the one part that was strongest.",
             "Afterwards I give you three things what was factually wrong, where the argument had a whole and the one part that was strongest."),
        ] {
            let v = check(expected, heard);
            assert_eq!(v["accepted"], true, "{expected} / {heard}: {v}");
        }
        for (word, hum_of) in [("hm", Some("hmm")), ("hmmm", Some("hmm")), ("mm", Some("mm")), ("mmm", Some("mm")), ("m", None), ("h", None), ("hhm", None), ("him", None)] {
            assert_eq!(hum(word), hum_of, "{word}");
        }
        // Still faults: another number, model or unit, a dropped negation, a different word.
        for (expected, heard) in [
            ("It scores close to GPT 4o's voice mode.", "It scores close to GPT-4.1's voice mode."),
            ("It scores close to GPT 4o's voice mode.", "It scores close to GPT-4's voice mode."),
            ("The model is Qwen3 VL 32B today.", "The model is Qwen 3 VL32M today."),
            ("The model is Qwen3 VL 32B today.", "The model is Qwen 3 VL30B today."),
            ("It is 98 metres above sea level.", "It is 98 kilometers above sea level."),
            ("It is 98 metres above sea level.", "It is 98 feet above sea level."),
            ("It is 98 metres above sea level.", "It is 98 above sea level."),
            ("The answer is no today.", "The answer is now today."),
            ("I do not know today.", "I do know today."),
            ("There is no reason to wait.", "There is know reason to wait."),
            ("It runs on the Mac today.", "It runs on the max today."),
            ("Is it MoE here?", "Is it more here?"),
        ] {
            let v = check(expected, heard);
            assert_eq!(v["accepted"], false, "{expected} / {heard}: {v}");
        }
    }

    /// Night 13–14 Nov sweep (12 Nov 22:56 to 13 Nov 17:46): the two sentences sent to the lighter voice, both check
    /// faults, and the Polish site name rejected on all three takes.
    #[test]
    fn sweep_1114_secondhand_thirty_second_and_pracuj_pass() {
        for (expected, heard) in [
            // 10:09, all three takes: "Second hand" ("2nd hand") heard "Secondhand".
            ("Second hand flats and rentals live on the portals and they own those listings.",
             "Secondhand flats and rentals live on the portals, and they own those listings."),
            // 13:34, all three takes: "thirty second" ("32nd") heard "30 seconds".
            ("That points back to video in its smallest form a twenty to thirty second screen clip of Heimdall doing real work linked from the top line of the CV.",
             "That points back to video in its smallest form, a 20 to 30 seconds screenclip of Heimdall doing real work, linked from the top line of the CV."),
            ("Record a thirty second clip.", "Record a 30-second clip."),
            ("It was the twenty second of May.", "It was the 22nd of May."),
            // 13:12, take 1: "Pracuj" heard "Pratsu".
            ("For BCF I need your yes, an hourly rate, and which stored Pracuj CV can go.",
             "For BCF I need your yes, an hourly rate, and which stored Pratsu CV can go."),
        ] {
            let v = check(expected, heard);
            assert_eq!(v["accepted"], true, "{expected} / {heard}: {v}");
        }
        assert_eq!(ordinal_word("2nd"), Some("second"));
        assert_eq!(ordinal_word("20th"), Some("twentieth"));
        assert_eq!(ordinal_word("22nd"), None);
        // Still faults: another number of seconds, another ordinal, a different compound, another name.
        for (expected, heard) in [
            ("Record a thirty second clip.", "Record a 40 seconds clip."),
            ("Record a thirty second clip.", "Record a 30 minutes clip."),
            ("Record a thirty second clip.", "Record a 33rd clip."),
            ("It was the twenty second of May.", "It was the 23rd of May."),
            ("It was the twenty second of May.", "It was the 30 seconds of May."),
            ("Second hand flats live on the portals.", "Third hand flats live on the portals."),
            ("Second hand flats live on the portals.", "Firsthand flats live on the portals."),
            ("Which stored Pracuj CV can go today?", "Which stored Indeed CV can go today?"),
            ("Which stored Pracuj CV can go today?", "Which stored CV can go today?"),
        ] {
            let v = check(expected, heard);
            assert_eq!(v["accepted"], false, "{expected} / {heard}: {v}");
        }
    }
    /// Voice-drop sweep 14 Nov: false rejections that each left the user 8-17 s of silence mid-reply ("an" heard "and" at
    /// 13:51 and 19:08, "or" heard "all" at 19:08, "c" heard "see" at 15:18, "T3.codes" heard "T3 dot codes" at 15:22).
    #[test]
    fn sweep_1115_function_words_letter_names_and_a_dotted_name_pass() {
        let spoken = |written: &str, heard: &str| check(&crate::drama3::normalize(written), heard);
        for (written, heard) in [
            ("When macOS says an app will damage your computer and should go in the bin, that's nearly always one of three things, a revoked certificate or a quarantine flag.",
             "When macOS says and app will damage your computer and should go in the bin, that's nearly always one of three things, a revoked certificate all a quarantine flag."),
            ("After that come four new posts, each with an hour of audio.", "After that come four new posts, each with and hour of audio."),
            ("Vella and Arsenal both open.", "Vella an Arsenal both open."),
            ("C the bold type and pixel art.", "See the bold type and pixel art."),
            ("Press key c to copy it.", "Press key see to copy it."),
            ("Pick option r now.", "Pick option are now."),
            ("Then y is the last column.", "Then why is the last column."),
            ("It names the qualities that give T3.codes its feel.", "It names the qualities that give T3 dot codes its feel."),
            ("It names the qualities that give T3.codes its feel.", "It names the qualities that give T3.codes its feel."),
            ("Open the file main.rs first.", "Open the file main dot rs first."),
            // Abbreviations keep no dot.
            ("We meet at 9 a.m. tomorrow.", "We meet at 9 a.m. tomorrow."),
            ("Fruit, e.g. apples, is fine.", "Fruit, e.g. apples, is fine."),
        ] {
            let v = spoken(written, heard);
            assert_eq!(v["accepted"], true, "{written} / {heard}: {v}");
        }
        // Still faults: real mishearings (16:15 "and" heard "in", 19:40 "auth" heard "R3"), a function word heard as
        // another, a letter heard as another letter's name, a dotted name with its part changed, and no free pass for
        // a short sentence with two function-word slips.
        for (written, heard) in [
            ("One is public and general, what any user's Heimdall is and can do.", "One is public in general, what any user's Heimdall is and can do."),
            ("The benchmark and the auth refactor all open.", "The benchmark and the R3 factor all open."),
            ("The benchmark and the auth refactor all open.", "The benchmark and the R3 refactor all open."),
            ("Take the train or the bus.", "Take the train in the bus."),
            ("Take the train or the bus.", "Take the train of the bus."),
            ("Press key c to copy it.", "Press key bee to copy it."),
            ("Press key c to copy it.", "Press key sea to cut it."),
            ("It gives T3.codes its feel.", "It gives T3 dot com its feel."),
            ("An app or a tool.", "And app all a tool."),
        ] {
            let v = spoken(written, heard);
            assert_eq!(v["accepted"], false, "{written} / {heard}: {v}");
        }
    }
}
#[cfg(test)]
mod sweep_1119_tests {
    use super::*;
    fn spoken(written: &str, heard: &str) -> Value {
        check(&crate::drama3::normalize(written), heard)
    }
    /// Voice-drop sweep 19 Nov (`Assistant/Research/night-pass-2026-11-19/voice-drops.md`): every take logged for the
    /// eleven check faults, each class with its own lines. Each sentence went to the lighter voice after three takes.
    #[test]
    fn sweep_1119_logged_check_faults_pass() {
        for (class, written, heard) in [
            // W1: two words heard as one.
            ("W1", "Your scrolling point is in scenes will carry several frames when the screen changed.",
             "Your scrolling pointers in scenes will carry several frames when the screen changed."),
            ("W1", "The mail tool can't do that yet, so a worker is adding it now. Archive, move to a category, mark as read, each with an undo.",
             "The mail tool can't do that yet, so a worker is adding it now. Archive, move to a category, markers read, each with an undo."),
            ("W1", "The mail tool can't do that yet, so a worker is adding it now. Archive, move to a category, mark as read, each with an undo.",
             "The mail tool can't do that yet, so a worker is adding it now. Archive, move to a category, markers red, each with an undo."),
            ("W1", "If you didn't hear my longer answer, it's on the island as text.", "If you didn't hear my longer answer, it's on the islanders text."),
            ("W1", "If you didn't hear my longer answer, it's on the island as text.", "If you didn't hear my longer answer, it's on the islander's text."),
            ("W1", "The Shorts pipeline got three real rules from you public at once, a window every three hours, and the beat climb for the next batch.",
             "The Shorts pipeline got three real rules from UPublic, at once a window every three hours, and the beat climb for the next batch."),
            ("W1", "The Shorts pipeline got three real rules from you public at once, a window every three hours, and the beat climb for the next batch.",
             "The Shorts pipeline got three real rules from UPublic at once a window every three hours and the beat climb for the next batch."),
            // W2: a spelled number's 's against a heard plural (regression of 110e07e6).
            ("W2", "One flaw in the test, the long one's builder ran the beat check on its own, though it was told not to.",
             "One flaw in the test, the Long Ones builder ran the beat check on its own, though it was told not to."),
            ("W2", "The builder gets more time and rounds, so every beat gets the attention the short one's had, and every picture actually shows its fact.",
             "The builder gets more time and rounds, so every beat gets the attention the short ones had, and every picture actually shows its fact."),
            ("W2", "The short ones stayed in space and used NASA's real spacesuit model.", "The short 1s stayed in space and used NASA's real spacesuit model."),
            ("W2", "The short one's stayed in space and used NASA's real spacesuit model.", "The short ones stayed in space and used NASA's real spacesuit model."),
            // W3: a clock hour with "pm" glued on.
            ("W3", "That puts protein folding at 7 PM tonight and the pendulum at 10 PM.", "That puts protein folding at 7pm tonight and the pendulum at 10pm."),
            ("W3", "We meet at 7 p.m. tonight.", "We meet at 7pm tonight."),
            // W4: a name that starts with a letter's name.
            ("W4", "I handed it to another worker, which is running now, you can see it on the right, as CV for Emfire.",
             "I handed it to another worker which is running now, you can see it on the right, as CV for Mfire."),
            ("W4", "This one, Emfire's junior AI and automation developer, came out on top.", "This one Mfire's junior AI and automation developer came out on top."),
            ("W4", "The Emfire application went out with the video.", "The MFire application went out with the video."),
            ("W4", "The Emfire application went out with the video.", "The M Fire application went out with the video."),
            // W5: digits heard for a syllable of a name.
            ("W5", "Nice to have: SQL on Oracle or Microsoft databases, Linux servers, VMware, FortiGate, PowerShell, English, and their system Nexus Eskulap.",
             "Nice to have SQL on Oracle or Microsoft databases, Linux servers, VMware, 40gate, PowerShell English, and their system Nexus EscuLab."),
            // W6: letters joined by "and".
            ("W6", "AI automation inside a company R and D at small firms.", "AI automation inside a company RD at small firms."),
            ("W6", "AI automation inside a company R and D at small firms.", "AI automation inside a company R&D at small firms."),
            // W7: money in the spoken form against the recognizer's "$".
            ("W7", "It cost 32 dollars and 58 cents and took about three hours, which is under the estimate.",
             "It cost $32.58 and took about three hours, which is under the estimate."),
            ("W7", "It cost 32 dollars and 5 cents.", "It cost $32.05."),
            // W9: hertz and decibels.
            ("W9", "The hum sits at 50 hertz and 30 decibels.", "The hum sits at 50 Hz and 30 dB."),
        ] {
            let v = spoken(written, heard);
            assert_eq!(v["accepted"], true, "{class}: {written} / {heard}: {v}");
        }
        // The existing number rule still holds.
        assert_eq!(words("seven's 7's it's"), ["7", "'s", "7", "'s", "it's"]);
    }
    /// The same rules never hide a changed number, a dropped word or another name.
    #[test]
    fn sweep_1119_rules_still_catch_real_faults() {
        for (class, written, heard) in [
            ("W1", "Your scrolling point in scenes will carry several frames.", "Your scrolling pointers in scenes will carry several frames."),
            ("W1", "Your scrolling point is in scenes will carry several frames.", "Your scrolling pointer in scenes will carry several frames."),
            ("W1", "It came from you public at once.", "It came from you republic at once."),
            ("W2", "The builder ran version seven's check.", "The builder ran version 6's check."),
            ("W2", "The short one's had more time.", "The short twos had more time."),
            ("W3", "That puts protein folding at 7 PM tonight.", "That puts protein folding at 8pm tonight."),
            ("W4", "I handed it on as CV for Emfire.", "I handed it on as CV for M5."),
            ("W4", "I handed it on as CV for Emfire.", "I handed it on as CV for Mfile."),
            ("W5", "It costs 14 a month.", "It costs 40 a month."),
            ("W5", "Linux servers, VMware, FortiGate, PowerShell.", "Linux servers, VMware, 50gate, PowerShell."),
            ("W6", "AI automation inside a company R and D at small firms.", "AI automation inside a company RT at small firms."),
            ("W7", "It cost 32 dollars and 58 cents and took about three hours.", "It cost $32.85 and took about three hours."),
            ("W7", "It cost 32 dollars and 58 cents and took about three hours.", "It cost 32 euros 58 and took about three hours."),
            ("W9", "The hum sits at 50 hertz.", "The hum sits at 60 Hz."),
        ] {
            let v = spoken(written, heard);
            assert_eq!(v["accepted"], false, "{class}: {written} / {heard}: {v}");
        }
    }
}
#[cfg(test)]
#[path = "coverage_sweep_1127_tests.rs"]
mod sweep_1127_tests;
