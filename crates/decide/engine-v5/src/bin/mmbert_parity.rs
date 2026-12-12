//! Decider V9 mmBERT: the engine against the Python scorer (lab/decider-v9-small, `modernbert.py`) on sample rows.
//!
//!   mmbert_parity <checkpoint folder> <rows.jsonl>
//!
//! Each row: {"id", "text" (the input text, marker included), "ids" (prep.py's token ids), "logits": {head: [...]}}
//! from the Python model at the checkpoint's BF16. Checks the ids match, then every head's calibrated probabilities:
//! the same argmax and the largest difference. Prints one line a row and a summary; exits 1 on any failure.
use d1v5_engine::mmbert::{MmBert, HEADS};
use std::io::BufRead;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    anyhow::ensure!(args.len() == 3 || args.len() == 4, "usage: mmbert_parity <checkpoint> <rows.jsonl> [bf16|fp16]");
    let dt = if args.get(3).map(String::as_str) == Some("fp16") { mlx_rs::Dtype::Float16 } else { mlx_rs::Dtype::Bfloat16 };
    let m = MmBert::load_with(std::path::Path::new(&args[1]), dt)?;
    println!("compute {dt:?}");
    let (mut worst, mut fails, mut n, mut ms) = (0f32, 0, 0, vec![]);
    for line in std::io::BufReader::new(std::fs::File::open(&args[2])?).lines() {
        let row: serde_json::Value = serde_json::from_str(&line?)?;
        let text = row["text"].as_str().unwrap();
        let ids = m.ids(text)?;
        let want_ids: Vec<u32> = row["ids"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as u32).collect();
        let ids_ok = ids == want_ids;
        let t0 = std::time::Instant::now();
        let got = m.logits(&ids)?;
        ms.push(t0.elapsed().as_secs_f64() * 1e3);
        let mut row_worst = 0f32;
        let mut same = true;
        for h in HEADS {
            let want: Vec<f32> = row["logits"][h].as_array().unwrap().iter().map(|v| v.as_f64().unwrap() as f32).collect();
            let (pg, pw) = (d1v5_engine::softmax(&got[h], m.temperature), d1v5_engine::softmax(&want, m.temperature));
            let am = |p: &[f32]| p.iter().enumerate().fold(0, |b, (i, v)| if *v > p[b] { i } else { b });
            same &= am(&pg) == am(&pw);
            row_worst = row_worst.max(pg.iter().zip(&pw).map(|(a, b)| (a - b).abs()).fold(0., f32::max));
        }
        let ok = ids_ok && same && row_worst < 0.02;
        fails += !ok as usize;
        worst = worst.max(row_worst);
        n += 1;
        println!("{} tokens {} ids {} argmax {} max |dp| {:.5} {:.1} ms {}", row["id"].as_str().unwrap_or("?"), ids.len(),
                 if ids_ok { "same" } else { "DIFFER" }, if same { "same" } else { "DIFFER" }, row_worst, ms[ms.len() - 1], if ok { "ok" } else { "FAIL" });
    }
    ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
    println!("rows {n}, failed {fails}, largest probability difference {worst:.5}, median {:.1} ms (first row includes warm-up)", ms[ms.len() / 2]);
    if fails > 0 {
        std::process::exit(1);
    }
    Ok(())
}
