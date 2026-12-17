// The C++ side of the Rust port's card checks (rust/src/bin/cards_check.rs prints the same lines). The C libraries'
// seven-card ranks over every seven-card hand, their hand indices over every preflop, flop and turn hand and random
// river hands, and the data pack's buckets on random hands, each as hashes per block; the two outputs must be equal.
#include <cstdint>
#include <cstdio>
#include <cstring>
#include <string>
#include <vector>

#include "kestrel/buckets.hpp"

#define _Bool bool
extern "C" {
#include "hand_index.h"
int evaluate_7cards(int a, int b, int c, int d, int e, int f, int g);
}

namespace {

struct Fnv {
    uint64_t h = 0xcbf29ce484222325ull;
    void add(uint64_t v) { h = (h ^ v) * 0x100000001b3ull; }
};

struct Mix {
    uint64_t x;
    uint64_t next() {
        uint64_t z = (x += 0x9e3779b97f4a7c15ull);
        z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ull;
        z = (z ^ (z >> 27)) * 0x94d049bb133111ebull;
        return z ^ (z >> 31);
    }
    void deal(uint8_t* c, int n) {  // n distinct cards, in the order drawn
        bool used[52] = {false};
        for (int i = 0; i < n; ++i) {
            int x;
            do x = int(next() % 52); while (used[x]);
            used[x] = true, c[i] = uint8_t(x);
        }
    }
};

}

int main(int argc, char** argv) {
    std::string pack;
    long river = 20000000, bucket_hands = 100000;
    for (int i = 1; i < argc; ++i) {
        if (!std::strcmp(argv[i], "--pack") && i + 1 < argc) pack = argv[++i];
        else if (!std::strcmp(argv[i], "--river") && i + 1 < argc) river = std::atol(argv[++i]);
        else if (!std::strcmp(argv[i], "--bucket-hands") && i + 1 < argc) bucket_hands = std::atol(argv[++i]);
    }

    // every seven-card hand, a block per first two cards
    long classes[10] = {0};
    const int top[] = {10, 166, 322, 1599, 1609, 2467, 3325, 6185, 7462};
    for (int a = 0; a < 52; ++a)
        for (int b = a + 1; b < 48; ++b) {
            Fnv f;
            for (int c = b + 1; c < 52; ++c)
                for (int d = c + 1; d < 52; ++d)
                    for (int e = d + 1; e < 52; ++e)
                        for (int g = e + 1; g < 52; ++g)
                            for (int h = g + 1; h < 52; ++h) {
                                int r = evaluate_7cards(a, b, c, d, e, g, h);
                                f.add(uint64_t(r));
                                int k = 0;
                                while (r > top[k]) ++k;
                                ++classes[k];
                            }
            std::printf("eval7 %d %d %016llx\n", a, b, (unsigned long long)f.h);
        }
    std::printf("eval7 classes");
    for (int k = 0; k < 9; ++k) std::printf(" %ld", classes[k]);
    std::printf("\n");

    hand_indexer_t pre, flop, turn, riv;
    const uint8_t c1[] = {2}, c2[] = {2, 3}, c3[] = {2, 4}, c4[] = {2, 5};
    if (!hand_indexer_init(1, c1, &pre) || !hand_indexer_init(2, c2, &flop) || !hand_indexer_init(2, c3, &turn) ||
        !hand_indexer_init(2, c4, &riv))
        return 1;
    std::printf("sizes %llu %llu %llu %llu\n", (unsigned long long)hand_indexer_size(&pre, 0),
                (unsigned long long)hand_indexer_size(&flop, 1), (unsigned long long)hand_indexer_size(&turn, 1),
                (unsigned long long)hand_indexer_size(&riv, 1));
    {
        Fnv f;
        for (int a = 0; a < 52; ++a)
            for (int b = 0; b < 52; ++b)
                if (a != b) {
                    uint8_t c[2] = {uint8_t(a), uint8_t(b)};
                    f.add(hand_index_last(&pre, c));
                }
        std::printf("index pre %016llx\n", (unsigned long long)f.h);
    }
    // every flop and turn hand, a block per hole pair
    for (int a = 0; a < 52; ++a)
        for (int b = a + 1; b < 52; ++b) {
            Fnv ff, ft;
            uint8_t c[6] = {uint8_t(a), uint8_t(b)};
            for (int x = 0; x < 52; ++x) {
                if (x == a || x == b) continue;
                for (int y = x + 1; y < 52; ++y) {
                    if (y == a || y == b) continue;
                    for (int z = y + 1; z < 52; ++z) {
                        if (z == a || z == b) continue;
                        c[2] = uint8_t(x), c[3] = uint8_t(y), c[4] = uint8_t(z);
                        ff.add(hand_index_last(&flop, c));
                        for (int w = z + 1; w < 52; ++w) {
                            if (w == a || w == b) continue;
                            c[5] = uint8_t(w);
                            ft.add(hand_index_last(&turn, c));
                        }
                    }
                }
            }
            std::printf("index flop %d %d %016llx\n", a, b, (unsigned long long)ff.h);
            std::printf("index turn %d %d %016llx\n", a, b, (unsigned long long)ft.h);
        }
    {
        Mix m{1};
        Fnv f;
        uint8_t c[7];
        for (long i = 1; i <= river; ++i) {
            m.deal(c, 7);
            f.add(hand_index_last(&riv, c));
            if (i % 1000000 == 0 || i == river) std::printf("index river %ld %016llx\n", i, (unsigned long long)f.h);
        }
    }

    if (!pack.empty()) {
        kestrel::buckets_init(pack);
        const int ns[] = {2, 5, 6, 7};
        for (int n : ns) {
            Mix m{uint64_t(100 + n)};
            Fnv f;
            long hands = n == 7 ? bucket_hands / 10 : bucket_hands;
            for (long i = 0; i < hands; ++i) {
                uint8_t c8[7];
                int c[7];
                m.deal(c8, n);
                for (int k = 0; k < n; ++k) c[k] = c8[k];
                f.add(uint64_t(int64_t(kestrel::bucket_of(c, n))));
            }
            std::printf("buckets %d %ld %016llx\n", n, hands, (unsigned long long)f.h);
        }
    }
    return 0;
}
