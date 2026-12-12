//! Demo fixture for BuildCache: a small, deterministic program whose
//! compilation is the cached build step. `--self-test` is the downstream
//! test that runs on every build, cold or warm.

mod crc;
mod lz;
mod sieve;

fn report() -> Vec<String> {
    let primes = sieve::primes_up_to(200_000);
    let text = include_str!("corpus.txt");
    let packed = lz::compress(text.as_bytes());
    let unpacked = lz::decompress(&packed).unwrap_or_default();
    vec![
        format!("primes<=200000: {}", primes.len()),
        format!("last prime: {}", primes.last().copied().unwrap_or(0)),
        format!("crc32(\"123456789\"): {:08x}", crc::crc32(b"123456789")),
        format!("crc32(corpus): {:08x}", crc::crc32(text.as_bytes())),
        format!("corpus bytes: {} -> {} compressed", text.len(), packed.len()),
        format!("round trip ok: {}", unpacked == text.as_bytes()),
    ]
}

fn self_test() -> Result<(), String> {
    let primes = sieve::primes_up_to(104_729);
    check(primes.len() == 10_000, "10000th prime is 104729")?;
    check(crc::crc32(b"123456789") == 0xcbf4_3926, "CRC-32 check value")?;
    check(crc::crc32(b"") == 0, "CRC-32 of empty input")?;
    for sample in [&b""[..], b"a", b"abababababababab", include_bytes!("corpus.txt")] {
        let packed = lz::compress(sample);
        check(lz::decompress(&packed).as_deref() == Some(sample), "LZ round trip")?;
    }
    check(lz::decompress(&[0xff, 0x00]).is_none(), "LZ rejects corrupt input")?;
    Ok(())
}

fn check(ok: bool, what: &str) -> Result<(), String> {
    if ok { Ok(()) } else { Err(format!("FAILED: {what}")) }
}

fn main() {
    match std::env::args().nth(1).as_deref() {
        Some("--self-test") => match self_test() {
            Ok(()) => println!("self-test ok"),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(1);
            }
        },
        Some("--write") => {
            // Generator stage: print the report and also write it to a file.
            let Some(path) = std::env::args().nth(2) else {
                eprintln!("usage: fixture --write <path>");
                std::process::exit(2);
            };
            let text: String = report().into_iter().map(|l| l + "\n").collect();
            print!("{text}");
            if let Err(e) = std::fs::write(&path, text) {
                eprintln!("cannot write {path}: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            for line in report() {
                println!("{line}");
            }
        }
    }
}
