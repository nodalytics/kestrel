//! The Rust side of the card checks: prints the same lines as the C++ `kestrel_cards_dump` (the C libraries), so the
//! two outputs must be equal. Seven-card ranks over every seven-card hand, hand indices over every preflop, flop and
//! turn hand and random river hands, the data pack's buckets on random hands; each as hashes per block.

use std::path::PathBuf;

use kestrel::cards::eval::evaluate_7cards;
use kestrel::cards::index::HandIndexer;
use kestrel::core::buckets::Buckets;

struct Fnv(u64);
impl Fnv {
    fn new() -> Fnv {
        Fnv(0xcbf29ce484222325)
    }
    fn add(&mut self, v: u64) {
        self.0 = (self.0 ^ v).wrapping_mul(0x100000001b3);
    }
}

struct Mix(u64);
impl Mix {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e3779b97f4a7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d049bb133111eb);
        z ^ (z >> 31)
    }
    /// n distinct cards, in the order drawn
    fn deal(&mut self, c: &mut [u8]) {
        let mut used = [false; 52];
        for x in c.iter_mut() {
            let mut k = (self.next() % 52) as usize;
            while used[k] {
                k = (self.next() % 52) as usize;
            }
            used[k] = true;
            *x = k as u8;
        }
    }
}

fn main() {
    let mut pack: Option<PathBuf> = None;
    let (mut river, mut bucket_hands) = (20_000_000u64, 100_000u64);
    let args: Vec<String> = std::env::args().collect();
    let mut i = 1;
    while i < args.len() {
        let next = args.get(i + 1).cloned().unwrap_or_default();
        match args[i].as_str() {
            "--pack" => pack = Some(PathBuf::from(next)),
            "--river" => river = next.parse().expect("--river N"),
            "--bucket-hands" => bucket_hands = next.parse().expect("--bucket-hands N"),
            a => panic!("unknown argument {a}"),
        }
        i += 2;
    }

    let mut classes = [0u64; 9];
    let top = [10u32, 166, 322, 1599, 1609, 2467, 3325, 6185, 7462];
    for a in 0..52u8 {
        for b in a + 1..48u8 {
            let mut f = Fnv::new();
            for c in b + 1..52 {
                for d in c + 1..52 {
                    for e in d + 1..52 {
                        for g in e + 1..52 {
                            for h in g + 1..52 {
                                let r = evaluate_7cards(a, b, c, d, e, g, h);
                                f.add(r as u64);
                                classes[top.iter().position(|&t| r <= t).unwrap()] += 1;
                            }
                        }
                    }
                }
            }
            println!("eval7 {a} {b} {:016x}", f.0);
        }
    }
    println!("eval7 classes {}", classes.map(|c| c.to_string()).join(" "));

    let pre = HandIndexer::new(&[2]).unwrap();
    let flop = HandIndexer::new(&[2, 3]).unwrap();
    let turn = HandIndexer::new(&[2, 4]).unwrap();
    let riv = HandIndexer::new(&[2, 5]).unwrap();
    println!(
        "sizes {} {} {} {}",
        pre.size(0),
        flop.size(1),
        turn.size(1),
        riv.size(1)
    );
    let mut f = Fnv::new();
    for a in 0..52u8 {
        for b in 0..52u8 {
            if a != b {
                f.add(pre.index_last(&[a, b]));
            }
        }
    }
    println!("index pre {:016x}", f.0);
    for a in 0..52u8 {
        for b in a + 1..52u8 {
            let (mut ff, mut ft) = (Fnv::new(), Fnv::new());
            let mut c = [a, b, 0, 0, 0, 0];
            let off = |x: u8| x == a || x == b;
            for x in (0..52u8).filter(|&x| !off(x)) {
                for y in (x + 1..52).filter(|&y| !off(y)) {
                    for z in (y + 1..52).filter(|&z| !off(z)) {
                        (c[2], c[3], c[4]) = (x, y, z);
                        ff.add(flop.index_last(&c[..5]));
                        for w in (z + 1..52).filter(|&w| !off(w)) {
                            c[5] = w;
                            ft.add(turn.index_last(&c));
                        }
                    }
                }
            }
            println!("index flop {a} {b} {:016x}", ff.0);
            println!("index turn {a} {b} {:016x}", ft.0);
        }
    }
    let (mut m, mut f) = (Mix(1), Fnv::new());
    let mut c = [0u8; 7];
    for i in 1..=river {
        m.deal(&mut c);
        f.add(riv.index_last(&c));
        if i % 1_000_000 == 0 || i == river {
            println!("index river {i} {:016x}", f.0);
        }
    }

    if let Some(dir) = pack {
        let bk = Buckets::load(&dir).unwrap_or_else(|e| panic!("{e}"));
        for n in [2usize, 5, 6, 7] {
            let (mut m, mut f) = (Mix(100 + n as u64), Fnv::new());
            let hands = if n == 7 {
                bucket_hands / 10
            } else {
                bucket_hands
            };
            let mut c8 = [0u8; 7];
            for _ in 0..hands {
                m.deal(&mut c8[..n]);
                let c: Vec<i32> = c8[..n].iter().map(|&x| x as i32).collect();
                f.add(bk.bucket_of(&c) as i64 as u64);
            }
            println!("buckets {n} {hands} {:016x}", f.0);
        }
    }
}
