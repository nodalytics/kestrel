//! The C++ standard library's random numbers, as libstdc++ (GCC's, the Linux build's) makes them: mt19937_64 and the
//! uniform, exponential, normal and Poisson distributions. `field_icm` samples with them, so with the same seed the
//! Rust draws the same numbers as the Linux C++ and the two can be compared value by value. (Other standard libraries,
//! macOS's libc++ and MSVC's, make different numbers from the same distributions; the engine itself is standard.)

/// std::mt19937_64
pub struct Mt64 {
    mt: [u64; 312],
    i: usize,
}

impl Mt64 {
    pub fn new(seed: u64) -> Mt64 {
        let mut mt = [0u64; 312];
        mt[0] = seed;
        for i in 1..312 {
            mt[i] = 6364136223846793005u64
                .wrapping_mul(mt[i - 1] ^ (mt[i - 1] >> 62))
                .wrapping_add(i as u64);
        }
        Mt64 { mt, i: 312 }
    }

    pub fn next_u64(&mut self) -> u64 {
        const UPPER: u64 = 0xffff_ffff_8000_0000;
        const LOWER: u64 = 0x7fff_ffff;
        const A: u64 = 0xb502_6f5a_a966_19e9;
        if self.i >= 312 {
            // the standard refill in three runs, so no index wraps (a modulo on every word was the hot spot)
            let mt = &mut self.mt;
            let mix = |a: u64, b: u64, far: u64| {
                let y = (a & UPPER) | (b & LOWER);
                far ^ (y >> 1) ^ if y & 1 != 0 { A } else { 0 }
            };
            for k in 0..156 {
                mt[k] = mix(mt[k], mt[k + 1], mt[k + 156]);
            }
            for k in 156..311 {
                mt[k] = mix(mt[k], mt[k + 1], mt[k - 156]);
            }
            mt[311] = mix(mt[311], mt[0], mt[155]);
            self.i = 0;
        }
        let mut z = self.mt[self.i];
        self.i += 1;
        z ^= (z >> 29) & 0x5555_5555_5555_5555;
        z ^= (z << 17) & 0x71d6_7fff_eda6_0000;
        z ^= (z << 37) & 0xfff7_eee0_0000_0000;
        z ^ (z >> 43)
    }

    /// std::generate_canonical<double, 53>: one 64-bit draw over 2^64, below 1
    pub fn canonical(&mut self) -> f64 {
        let r = self.next_u64() as f64 / 18_446_744_073_709_551_616.0;
        if r >= 1.0 {
            1.0 - f64::EPSILON / 2.0
        } else {
            r
        }
    }

    /// std::uniform_real_distribution<double>(0, 1)
    pub fn uniform(&mut self) -> f64 {
        self.canonical()
    }

    /// std::uniform_int_distribution<u64>(0, b): Lemire's method, as libstdc++ draws from a 64-bit engine
    pub fn uniform_int(&mut self, b: u64) -> u64 {
        if b == u64::MAX {
            return self.next_u64();
        }
        let range = b + 1;
        let mut product = self.next_u64() as u128 * range as u128;
        let mut low = product as u64;
        if low < range {
            let threshold = range.wrapping_neg() % range;
            while low < threshold {
                product = self.next_u64() as u128 * range as u128;
                low = product as u64;
            }
        }
        (product >> 64) as u64
    }

    /// std::shuffle, as libstdc++ does it: positions drawn two at a time from one draw where the range allows
    pub fn shuffle<T>(&mut self, v: &mut [T]) {
        let n = v.len();
        if n == 0 {
            return;
        }
        let urange = n as u64;
        if u64::MAX / urange >= urange {
            let mut i = 1;
            if urange.is_multiple_of(2) {
                let d = self.uniform_int(1) as usize;
                v.swap(i, d);
                i += 1;
            }
            while i != n {
                let r = i as u64 + 1;
                let x = self.uniform_int(r * (r + 1) - 1);
                v.swap(i, (x / (r + 1)) as usize);
                i += 1;
                v.swap(i, (x % (r + 1)) as usize);
                i += 1;
            }
            return;
        }
        for i in 1..n {
            let d = self.uniform_int(i as u64) as usize;
            v.swap(i, d);
        }
    }

    /// std::exponential_distribution<double>(1)
    pub fn exponential(&mut self) -> f64 {
        -(1.0 - self.canonical()).ln()
    }
}

/// std::mt19937 (32-bit): the engine behaviour_check deals its synthetic tables with
pub struct Mt32 {
    mt: [u32; 624],
    i: usize,
}

impl Mt32 {
    pub fn new(seed: u32) -> Mt32 {
        let mut mt = [0u32; 624];
        mt[0] = seed;
        for i in 1..624 {
            mt[i] = 1812433253u32
                .wrapping_mul(mt[i - 1] ^ (mt[i - 1] >> 30))
                .wrapping_add(i as u32);
        }
        Mt32 { mt, i: 624 }
    }

    pub fn next_u32(&mut self) -> u32 {
        if self.i >= 624 {
            let mt = &mut self.mt;
            let mix = |a: u32, b: u32, far: u32| {
                let y = (a & 0x8000_0000) | (b & 0x7fff_ffff);
                far ^ (y >> 1) ^ if y & 1 != 0 { 0x9908_b0df } else { 0 }
            };
            for k in 0..227 {
                mt[k] = mix(mt[k], mt[k + 1], mt[k + 397]);
            }
            for k in 227..623 {
                mt[k] = mix(mt[k], mt[k + 1], mt[k - 227]);
            }
            mt[623] = mix(mt[623], mt[0], mt[396]);
            self.i = 0;
        }
        let mut y = self.mt[self.i];
        self.i += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }

    /// std::generate_canonical<double, 53> on a 32-bit engine: two draws, the second the high word
    pub fn canonical(&mut self) -> f64 {
        let lo = self.next_u32() as f64;
        let hi = self.next_u32() as f64;
        let r = (lo + hi * 4_294_967_296.0) / 18_446_744_073_709_551_616.0;
        if r >= 1.0 {
            1.0 - f64::EPSILON / 2.0
        } else {
            r
        }
    }
}

/// std::lognormal_distribution<double>(m, s): exp of a normal draw
pub fn lognormal(n: &mut Normal, g: &mut Mt64, m: f64, s: f64) -> f64 {
    (m + s * n.sample(g)).exp()
}

/// std::normal_distribution<double>(0, 1): the polar method, keeping the second number of each pair
#[derive(Default)]
pub struct Normal {
    saved: Option<f64>,
}

impl Normal {
    pub fn sample(&mut self, g: &mut Mt64) -> f64 {
        if let Some(s) = self.saved.take() {
            return s;
        }
        let (mut x, mut y, mut r2);
        loop {
            x = 2.0 * g.canonical() - 1.0;
            y = 2.0 * g.canonical() - 1.0;
            r2 = x * x + y * y;
            if !(r2 > 1.0 || r2 == 0.0) {
                break;
            }
        }
        let mult = (-2.0 * r2.ln() / r2).sqrt();
        self.saved = Some(x * mult);
        y * mult
    }
}

/// a draw of std::poisson_distribution<long>(mean), made fresh (as field_icm makes one per draw)
pub fn poisson(g: &mut Mt64, mean: f64) -> i64 {
    if mean < 12.0 {
        let thr = (-mean).exp();
        let (mut x, mut prod) = (0i64, 1.0f64);
        loop {
            prod *= g.canonical();
            x += 1;
            if prod <= thr {
                return x - 1;
            }
        }
    }
    // Devroye's rejection algorithm, step for step as libstdc++ has it
    let m = mean.floor();
    let lm_thr = mean.ln();
    let lfm = super::lgamma(m + 1.0);
    let sm = m.sqrt();
    let pi_4 = std::f64::consts::FRAC_PI_4;
    let dx = (2.0 * m * (32.0 * m / pi_4).ln()).sqrt();
    let d = 6.0f64.max(m.min(dx)).round();
    let cx = 2.0 * m + d;
    let scx = (cx / 2.0).sqrt();
    let one_cx = 1.0 / cx;
    let c2b = (pi_4 * cx).sqrt() * one_cx.exp();
    let cb = 2.0 * cx * (-d * one_cx * (1.0 + d / 2.0)).exp() / d;

    let naf = (1.0 - f64::EPSILON) / 2.0;
    let thr = i64::MAX as f64 + naf;
    let spi_2 = 1.253_314_137_315_500_3_f64;
    let c1 = sm * spi_2;
    let c2 = c2b + c1;
    let c3 = c2 + 1.0;
    let c4 = c3 + 1.0;
    let r178 = 0.012_820_512_820_512_82_f64;
    let e178 = 1.012_903_047_932_001_9_f64;
    let c5 = c4 + e178;
    let c = cb + c5;
    let two_cx = 2.0 * (2.0 * m + d);
    let mut nd = Normal::default();
    loop {
        let u = c * g.canonical();
        let e = -(1.0 - g.canonical()).ln();
        let mut w = 0.0;
        let x;
        if u <= c1 {
            let n = nd.sample(g);
            let y = -n.abs() * sm - 1.0;
            x = y.floor();
            w = -n * n / 2.0;
            if x < -m {
                continue;
            }
        } else if u <= c2 {
            let n = nd.sample(g);
            let y = 1.0 + n.abs() * scx;
            x = y.ceil();
            w = y * (2.0 - y) * one_cx;
            if x > d {
                continue;
            }
        } else if u <= c3 {
            x = -1.0;
        } else if u <= c4 {
            x = 0.0;
        } else if u <= c5 {
            x = 1.0;
            w = r178;
        } else {
            let v = -(1.0 - g.canonical()).ln();
            let y = d + v * two_cx / d;
            x = y.ceil();
            w = -d * one_cx * (1.0 + y / 2.0);
        }
        let mut reject = w - e - x * lm_thr > lfm - super::lgamma(x + m + 1.0);
        reject |= x + m >= thr;
        if !reject {
            return (x + m + naf) as i64;
        }
    }
}

/// std::discrete_distribution<int>(w.begin(), w.end()) drawing once, as libstdc++: the weights over their sum (in
/// f64), cumulated with the last set to exactly 1, then the first cumulative at or above one canonical draw. Fewer
/// than two weights: 0, without a draw
pub fn discrete<T: Copy + Into<f64>>(w: &[T], g: &mut Mt64) -> usize {
    if w.len() < 2 {
        return 0;
    }
    let mut sum = 0.0f64;
    for &x in w {
        sum += x.into();
    }
    let mut cp = Vec::with_capacity(w.len());
    let mut acc = 0.0f64;
    for &x in w {
        acc += x.into() / sum;
        cp.push(acc);
    }
    *cp.last_mut().expect("two weights at least") = 1.0;
    let u = g.canonical();
    cp.partition_point(|&c| c < u)
}

/// std::sort as libstdc++ does it (introsort: median-of-three quicksort down to runs of 16, a heap sort past twice
/// log2(n) levels, then insertion sort). Not stable: where `less` ties, the order is libstdc++'s, which a later sum in
/// that order needs to come out to the same bits.
pub fn std_sort<T: Copy>(v: &mut [T], less: impl Fn(&T, &T) -> bool) {
    let n = v.len();
    if n < 2 {
        return;
    }
    introsort(
        v,
        0,
        n,
        2 * (usize::BITS - 1 - n.leading_zeros()) as usize,
        &less,
    );
    if n > 16 {
        insertion_sort(v, 0, 16, &less);
        for i in 16..n {
            linear_insert(v, i, &less);
        }
    } else {
        insertion_sort(v, 0, n, &less);
    }
}

fn introsort<T: Copy>(
    v: &mut [T],
    first: usize,
    mut last: usize,
    mut depth: usize,
    less: &impl Fn(&T, &T) -> bool,
) {
    while last - first > 16 {
        if depth == 0 {
            heap_sort(&mut v[first..last], less);
            return;
        }
        depth -= 1;
        let mid = first + (last - first) / 2;
        let (a, b, c) = (first + 1, mid, last - 1);
        let m = if less(&v[a], &v[b]) {
            if less(&v[b], &v[c]) {
                b
            } else if less(&v[a], &v[c]) {
                c
            } else {
                a
            }
        } else if less(&v[a], &v[c]) {
            a
        } else if less(&v[b], &v[c]) {
            c
        } else {
            b
        };
        v.swap(first, m);
        // the unguarded partition around v[first]
        let (mut lo, mut hi) = (first + 1, last);
        let cut = loop {
            while less(&v[lo], &v[first]) {
                lo += 1;
            }
            hi -= 1;
            while less(&v[first], &v[hi]) {
                hi -= 1;
            }
            if lo >= hi {
                break lo;
            }
            v.swap(lo, hi);
            lo += 1;
        };
        introsort(v, cut, last, depth, less);
        last = cut;
    }
}

fn insertion_sort<T: Copy>(v: &mut [T], first: usize, last: usize, less: &impl Fn(&T, &T) -> bool) {
    for i in first + 1..last {
        if less(&v[i], &v[first]) {
            let x = v[i];
            v.copy_within(first..i, first + 1);
            v[first] = x;
        } else {
            linear_insert(v, i, less);
        }
    }
}

fn linear_insert<T: Copy>(v: &mut [T], mut last: usize, less: &impl Fn(&T, &T) -> bool) {
    let x = v[last];
    while less(&x, &v[last - 1]) {
        v[last] = v[last - 1];
        last -= 1;
    }
    v[last] = x;
}

fn heap_sort<T: Copy>(v: &mut [T], less: &impl Fn(&T, &T) -> bool) {
    let len = v.len();
    if len >= 2 {
        let mut parent = (len - 2) / 2;
        loop {
            let x = v[parent];
            adjust_heap(v, parent, len, x, less);
            if parent == 0 {
                break;
            }
            parent -= 1;
        }
    }
    let mut last = len;
    while last > 1 {
        last -= 1;
        let x = v[last];
        v[last] = v[0];
        adjust_heap(v, 0, last, x, less);
    }
}

fn adjust_heap<T: Copy>(
    v: &mut [T],
    mut hole: usize,
    len: usize,
    x: T,
    less: &impl Fn(&T, &T) -> bool,
) {
    let top = hole;
    let mut second = hole;
    while second < (len - 1) / 2 {
        second = 2 * (second + 1);
        if less(&v[second], &v[second - 1]) {
            second -= 1;
        }
        v[hole] = v[second];
        hole = second;
    }
    if len & 1 == 0 && second == (len - 2) / 2 {
        second = 2 * (second + 1);
        v[hole] = v[second - 1];
        hole = second - 1;
    }
    let mut parent = hole.wrapping_sub(1) / 2;
    while hole > top && less(&v[parent], &x) {
        v[hole] = v[parent];
        hole = parent;
        parent = hole.wrapping_sub(1) / 2;
    }
    v[hole] = x;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mt19937_64_matches_the_standard() {
        // the C++ standard's check: the 10000th number from the default seed
        let mut g = Mt64::new(5489);
        for _ in 0..9999 {
            g.next_u64();
        }
        assert_eq!(g.next_u64(), 9981545732273789042);
    }
}
