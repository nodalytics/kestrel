//! Suit-isomorphic hand indexing, ported from Kevin Waugh's hand-isomorphism (hand_index.c). The index numbering must
//! be the C library's exactly, because the data pack's bucket files are laid out by it; `cards_check` compares the two
//! exhaustively. Cards are rank * 4 + suit. Only what Kestrel uses is ported: building an indexer and indexing a hand
//! on its last round (no unindexing, no incremental state across calls).

use std::sync::OnceLock;

const SUITS: usize = 4;
const RANKS: usize = 13;
const CARDS: usize = 52;
const MAX_ROUNDS: usize = 8;
const ROUND_SHIFT: u32 = 4;
const ROUND_MASK: u32 = 0xf;

struct Static {
    equal: [[bool; SUITS]; 1 << (SUITS - 1)],
    ncr_ranks: [[u32; RANKS + 1]; RANKS + 1],
    rank_set_to_index: Vec<u32>,
    suit_permutations: Vec<[usize; SUITS]>,
}

/// C(n, k) for k <= 4 (the C library's nCr_groups table, computed on demand; exact for every n the indexers reach)
fn ncr_groups(n: u64, k: usize) -> u64 {
    if k as u64 > n {
        return 0;
    }
    let mut r: u128 = 1;
    for i in 0..k as u128 {
        r = r * (n as u128 - i) / (i + 1);
    }
    r as u64
}

fn statics() -> &'static Static {
    static S: OnceLock<Static> = OnceLock::new();
    S.get_or_init(|| {
        let mut equal = [[false; SUITS]; 1 << (SUITS - 1)];
        for (i, row) in equal.iter_mut().enumerate() {
            for (j, e) in row.iter_mut().enumerate().skip(1) {
                *e = i & (1 << (j - 1)) != 0;
            }
        }
        let mut nth_unset = vec![[0xffu8; RANKS]; 1 << RANKS];
        for (i, row) in nth_unset.iter_mut().enumerate() {
            let mut set = !i & ((1 << RANKS) - 1);
            for x in row.iter_mut() {
                *x = if set != 0 {
                    set.trailing_zeros() as u8
                } else {
                    0xff
                };
                set &= set.wrapping_sub(1);
            }
        }
        let mut ncr_ranks = [[0u32; RANKS + 1]; RANKS + 1];
        ncr_ranks[0][0] = 1;
        for i in 1..=RANKS {
            ncr_ranks[i][0] = 1;
            ncr_ranks[i][i] = 1;
            for j in 1..i {
                ncr_ranks[i][j] = ncr_ranks[i - 1][j - 1] + ncr_ranks[i - 1][j];
            }
        }
        let mut rank_set_to_index = vec![0u32; 1 << RANKS];
        for (i, x) in rank_set_to_index.iter_mut().enumerate() {
            let mut set = i;
            let mut j = 1;
            while set != 0 {
                *x += ncr_ranks[set.trailing_zeros() as usize][j];
                j += 1;
                set &= set - 1;
            }
        }
        let num_permutations: usize = (2..=SUITS).product();
        let mut suit_permutations = vec![[0usize; SUITS]; num_permutations];
        for (i, p) in suit_permutations.iter_mut().enumerate() {
            let (mut index, mut used) = (i, 0usize);
            for (j, x) in p.iter_mut().enumerate() {
                let suit = index % (SUITS - j);
                index /= SUITS - j;
                let shifted = nth_unset[used][suit] as usize;
                *x = shifted;
                used |= 1 << shifted;
            }
        }
        Static {
            equal,
            ncr_ranks,
            rank_set_to_index,
            suit_permutations,
        }
    })
}

/// a hand indexer for a sequence of rounds (2 hole cards, then 3 or 4 or 5 board cards, as Kestrel builds them)
pub struct HandIndexer {
    rounds: usize,
    cards_per_round: Vec<u8>,
    configuration: Vec<Vec<[u32; SUITS]>>,
    configuration_to_offset: Vec<Vec<u64>>,
    configuration_to_equal: Vec<Vec<u32>>,
    permutation_to_configuration: Vec<Vec<u32>>,
    permutation_to_pi: Vec<Vec<u32>>,
    round_size: Vec<u64>,
}

/// every way to split each round's cards among the four suits; `canonical` keeps only splits that are sorted
/// (descending suit by suit, as the C library's enumerate_configurations), otherwise all (enumerate_permutations)
fn enumerate(
    cards_per_round: &[u8],
    canonical: bool,
    observe: &mut dyn FnMut(usize, &[u32; SUITS]),
) {
    #[allow(clippy::too_many_arguments)]
    fn rec(
        cpr: &[u8],
        canonical: bool,
        round: usize,
        remaining: u32,
        suit: usize,
        equal: u32,
        used: &mut [u32; SUITS],
        conf: &mut [u32; SUITS],
        observe: &mut dyn FnMut(usize, &[u32; SUITS]),
    ) {
        let rounds = cpr.len();
        if suit == SUITS {
            observe(round, conf);
            if round + 1 < rounds {
                rec(
                    cpr,
                    canonical,
                    round + 1,
                    cpr[round + 1] as u32,
                    0,
                    equal,
                    used,
                    conf,
                    observe,
                );
            }
            return;
        }
        let min = if suit == SUITS - 1 { remaining } else { 0 };
        let mut max = (RANKS as u32 - used[suit]).min(remaining);
        let shift = ROUND_SHIFT * (rounds - round - 1) as u32;
        let mut previous = RANKS as u32 + 1;
        let was_equal = canonical && equal & (1 << suit) != 0;
        if was_equal {
            previous = conf[suit - 1] >> shift & ROUND_MASK;
            max = max.min(previous);
        }
        let (old_conf, old_used) = (conf[suit], used[suit]);
        for i in min..=max {
            let new_equal =
                (equal & !(1 << suit)) | (((was_equal && i == previous) as u32) << suit);
            used[suit] = old_used + i;
            conf[suit] = old_conf | i << shift;
            rec(
                cpr,
                canonical,
                round,
                remaining - i,
                suit + 1,
                new_equal,
                used,
                conf,
                observe,
            );
            conf[suit] = old_conf;
            used[suit] = old_used;
        }
    }
    let (mut used, mut conf) = ([0u32; SUITS], [0u32; SUITS]);
    rec(
        cards_per_round,
        canonical,
        0,
        cards_per_round[0] as u32,
        0,
        (1 << SUITS) - 2,
        &mut used,
        &mut conf,
        observe,
    );
}

impl HandIndexer {
    /// as hand_indexer_init; None where the C library returns false
    pub fn new(cards_per_round: &[u8]) -> Option<HandIndexer> {
        let rounds = cards_per_round.len();
        if rounds == 0
            || rounds > MAX_ROUNDS
            || cards_per_round.iter().map(|&c| c as usize).sum::<usize>() > CARDS
        {
            return None;
        }
        let st = statics();
        let shift = |round: usize| ROUND_SHIFT * (rounds - round - 1) as u32;

        // the canonical configurations of each round, ascending (the C library inserts them in this order)
        let mut configuration: Vec<Vec<[u32; SUITS]>> = vec![Vec::new(); rounds];
        enumerate(cards_per_round, true, &mut |round, conf| {
            configuration[round].push(*conf)
        });
        let mut configuration_to_offset = vec![Vec::new(); rounds];
        let mut configuration_to_equal = vec![Vec::new(); rounds];
        let mut round_size = vec![0u64; rounds];
        for round in 0..rounds {
            configuration[round].sort_unstable();
            let mut accum = 0u64;
            for conf in &configuration[round] {
                let mut offset = 1u64;
                let mut equal = 0u32;
                let mut i = 0;
                while i < SUITS {
                    let mut size = 1u64;
                    let mut remaining = RANKS;
                    for j in 0..=round {
                        let ranks = (conf[i] >> shift(j) & ROUND_MASK) as usize;
                        size *= st.ncr_ranks[remaining][ranks] as u64;
                        remaining -= ranks;
                    }
                    let mut j = i + 1;
                    while j < SUITS && conf[j] == conf[i] {
                        j += 1;
                    }
                    offset = offset.wrapping_mul(ncr_groups(size + (j - i) as u64 - 1, j - i));
                    for k in i + 1..j {
                        equal |= 1 << k;
                    }
                    i = j;
                }
                configuration_to_offset[round].push(accum);
                configuration_to_equal[round].push(equal >> 1);
                accum = accum.wrapping_add(offset);
            }
            round_size[round] = accum;
        }

        // every split of the cards among the suits, to its configuration and the suit order that sorts it
        let perm_index = |round: usize, count: &[u32; SUITS]| {
            let (mut idx, mut mult) = (0usize, 1usize);
            for (i, &c) in cards_per_round.iter().enumerate().take(round + 1) {
                let mut remaining = c as usize;
                for &n in count.iter().take(SUITS - 1) {
                    let size = (n >> shift(i) & ROUND_MASK) as usize;
                    idx += mult * size;
                    mult *= remaining + 1;
                    remaining -= size;
                }
            }
            idx
        };
        let mut permutations = vec![0usize; rounds];
        enumerate(cards_per_round, false, &mut |round, count| {
            permutations[round] = permutations[round].max(perm_index(round, count) + 1);
        });
        let mut permutation_to_configuration: Vec<Vec<u32>> =
            permutations.iter().map(|&n| vec![0; n]).collect();
        let mut permutation_to_pi: Vec<Vec<u32>> =
            permutations.iter().map(|&n| vec![0; n]).collect();
        enumerate(cards_per_round, false, &mut |round, count| {
            let idx = perm_index(round, count);
            let mut pi = [0usize, 1, 2, 3];
            for i in 1..SUITS {
                let pi_i = pi[i];
                let mut j = i;
                while j > 0 && count[pi_i] > count[pi[j - 1]] {
                    pi[j] = pi[j - 1];
                    j -= 1;
                }
                pi[j] = pi_i;
            }
            let (mut pi_idx, mut pi_mult, mut pi_used) = (0usize, 1usize, 0usize);
            for (i, &p) in pi.iter().enumerate() {
                let bit = 1usize << p;
                let smaller = ((bit - 1) & pi_used).count_ones() as usize;
                pi_idx += (p - smaller) * pi_mult;
                pi_mult *= SUITS - i;
                pi_used |= bit;
            }
            permutation_to_pi[round][idx] = pi_idx as u32;
            let sorted = [count[pi[0]], count[pi[1]], count[pi[2]], count[pi[3]]];
            let (mut low, mut high) = (0usize, configuration[round].len());
            while low < high {
                let mid = (low + high) / 2;
                match configuration[round][mid].cmp(&sorted) {
                    std::cmp::Ordering::Greater => high = mid,
                    std::cmp::Ordering::Equal => {
                        low = mid;
                        high = mid;
                    }
                    std::cmp::Ordering::Less => low = mid + 1,
                }
            }
            permutation_to_configuration[round][idx] = low as u32;
        });

        Some(HandIndexer {
            rounds,
            cards_per_round: cards_per_round.to_vec(),
            configuration,
            configuration_to_offset,
            configuration_to_equal,
            permutation_to_configuration,
            permutation_to_pi,
            round_size,
        })
    }

    /// the number of indices on a round (hand_indexer_size)
    pub fn size(&self, round: usize) -> u64 {
        self.round_size[round]
    }

    /// the hand's index on the last round (hand_index_last); `cards` holds every round's cards in order
    pub fn index_last(&self, cards: &[u8]) -> u64 {
        let st = statics();
        let mut suit_index_st = [0u64; SUITS];
        let mut suit_multiplier_st = [1u64; SUITS];
        let mut used_ranks = [0u32; SUITS];
        let (mut permutation_index, mut permutation_multiplier) = (0usize, 1usize);
        let mut index = 0u64;
        let mut at = 0usize;
        for round in 0..self.rounds {
            let n = self.cards_per_round[round] as usize;
            let mut ranks = [0u32; SUITS];
            let mut shifted = [0u32; SUITS];
            for &c in &cards[at..at + n] {
                let (rank, suit) = ((c >> 2) as u32, (c & 3) as usize);
                let bit = 1u32 << rank;
                ranks[suit] |= bit;
                shifted[suit] |= bit >> ((bit - 1) & used_ranks[suit]).count_ones();
            }
            at += n;
            for i in 0..SUITS {
                let used_size = used_ranks[i].count_ones() as usize;
                let this_size = ranks[i].count_ones() as usize;
                suit_index_st[i] +=
                    suit_multiplier_st[i] * st.rank_set_to_index[shifted[i] as usize] as u64;
                suit_multiplier_st[i] *= st.ncr_ranks[RANKS - used_size][this_size] as u64;
                used_ranks[i] |= ranks[i];
            }
            let mut remaining = n;
            for r in ranks.iter().take(SUITS - 1) {
                let this_size = r.count_ones() as usize;
                permutation_index += permutation_multiplier * this_size;
                permutation_multiplier *= remaining + 1;
                remaining -= this_size;
            }

            let configuration =
                self.permutation_to_configuration[round][permutation_index] as usize;
            let pi_index = self.permutation_to_pi[round][permutation_index] as usize;
            let equal_index = self.configuration_to_equal[round][configuration] as usize;
            let offset = self.configuration_to_offset[round][configuration];
            let pi = &st.suit_permutations[pi_index];
            let mut si = [0u64; SUITS];
            let mut sm = [0u64; SUITS];
            for i in 0..SUITS {
                si[i] = suit_index_st[pi[i]];
                sm[i] = suit_multiplier_st[pi[i]];
            }
            let eq = &st.equal[equal_index];
            let mut swap = |si: &mut [u64; SUITS], u: usize, v: usize| {
                if si[u] > si[v] {
                    si.swap(u, v);
                }
            };
            index = offset;
            let mut multiplier = 1u64;
            let mut i = 0;
            while i < SUITS {
                let (part, size);
                if i + 1 < SUITS && eq[i + 1] {
                    if i + 2 < SUITS && eq[i + 2] {
                        if i + 3 < SUITS && eq[i + 3] {
                            swap(&mut si, i, i + 1);
                            swap(&mut si, i + 2, i + 3);
                            swap(&mut si, i, i + 2);
                            swap(&mut si, i + 1, i + 3);
                            swap(&mut si, i + 1, i + 2);
                            part = si[i]
                                + ncr_groups(si[i + 1] + 1, 2)
                                + ncr_groups(si[i + 2] + 2, 3)
                                + ncr_groups(si[i + 3] + 3, 4);
                            size = ncr_groups(sm[i] + 3, 4);
                            i += 4;
                        } else {
                            swap(&mut si, i, i + 1);
                            swap(&mut si, i, i + 2);
                            swap(&mut si, i + 1, i + 2);
                            part =
                                si[i] + ncr_groups(si[i + 1] + 1, 2) + ncr_groups(si[i + 2] + 2, 3);
                            size = ncr_groups(sm[i] + 2, 3);
                            i += 3;
                        }
                    } else {
                        swap(&mut si, i, i + 1);
                        part = si[i] + ncr_groups(si[i + 1] + 1, 2);
                        size = ncr_groups(sm[i] + 1, 2);
                        i += 2;
                    }
                } else {
                    part = si[i];
                    size = sm[i];
                    i += 1;
                }
                index += multiplier * part;
                multiplier *= size;
            }
        }
        index
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_the_known_counts() {
        assert_eq!(HandIndexer::new(&[2]).unwrap().size(0), 169);
        assert_eq!(HandIndexer::new(&[2, 3]).unwrap().size(1), 1_286_792);
        assert_eq!(HandIndexer::new(&[2, 4]).unwrap().size(1), 13_960_050);
        assert_eq!(HandIndexer::new(&[2, 5]).unwrap().size(1), 123_156_254);
    }

    #[test]
    fn preflop_covers_every_class_once_per_suit_pattern() {
        let ix = HandIndexer::new(&[2]).unwrap();
        let mut seen = [0u32; 169];
        for a in 0..52u8 {
            for b in 0..52u8 {
                if a != b {
                    seen[ix.index_last(&[a, b]) as usize] += 1;
                }
            }
        }
        // pairs: 6 combos x 2 orders; suited: 4 x 2; offsuit: 12 x 2
        let counts = seen;
        assert_eq!(counts.iter().filter(|&&c| c == 12).count(), 13);
        assert_eq!(counts.iter().filter(|&&c| c == 8).count(), 78);
        assert_eq!(counts.iter().filter(|&&c| c == 24).count(), 78);
    }

    #[test]
    fn isomorphic_hands_share_an_index_on_the_flop() {
        let ix = HandIndexer::new(&[2, 3]).unwrap();
        let swap_suits = |c: u8| (c & !3) | [2, 3, 0, 1][(c & 3) as usize];
        for h in [[0u8, 5, 9, 14, 51], [48, 49, 50, 51, 0], [3, 7, 11, 15, 19]] {
            let g: Vec<u8> = h.iter().map(|&c| swap_suits(c)).collect();
            assert_eq!(ix.index_last(&h), ix.index_last(&g));
        }
    }
}
