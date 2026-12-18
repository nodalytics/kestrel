#include "kestrel/icm.hpp"

#include <algorithm>
#include <cmath>
#include <numeric>
#include <random>
#include <bit>
#include <stdexcept>

namespace kestrel {

std::vector<double> icm(const std::vector<double>& stacks, const std::vector<double>& payouts) {
    const int P = int(stacks.size());
    if (P > 20) throw std::invalid_argument("icm: at most 20 players");
    const unsigned M = 1u << P;
    std::vector<double> s(P);
    double total = 0;
    for (int j = 0; j < P; ++j) total += s[j] = std::max(stacks[j], 0.0);
    std::vector<double> msum(M, 0.0), prob(M, 0.0), eq(P, 0.0);
    for (unsigned m = 1; m < M; ++m) {
        int j = std::countr_zero(m);
        msum[m] = msum[m & (m - 1)] + s[j];
    }
    prob[0] = 1.0;
    for (int k = 0; k < P; ++k) {
        double pay = k < int(payouts.size()) ? payouts[k] : 0.0;
        for (unsigned m = 0; m < M; ++m) {
            if (std::popcount(m) != k || prob[m] == 0.0) continue;
            double rem = std::max(total - msum[m], 1e-300);
            for (int j = 0; j < P; ++j) {
                if (m >> j & 1u) continue;
                double w = prob[m] * s[j] / rem;
                eq[j] += w * pay;
                if (k + 1 < P) prob[m | (1u << j)] += w;
            }
        }
    }
    return eq;
}

std::vector<double> icm_mw(const std::vector<double>& stacks, const std::vector<double>& payouts) {
    const int P = int(stacks.size());
    if (P > 20) throw std::invalid_argument("icm: at most 20 players");
    const unsigned M = 1u << P;
    double chips = 0;
    for (double x : stacks) chips += std::max(x, 0.0);
    std::vector<double> inv(P);
    double total = 0;
    for (int j = 0; j < P; ++j) total += inv[j] = 1.0 / std::max(stacks[j], 1e-9 * std::max(chips, 1.0));
    std::vector<double> isum(M, 0.0), prob(M, 0.0), eq(P, 0.0);
    for (unsigned m = 1; m < M; ++m) isum[m] = isum[m & (m - 1)] + inv[std::countr_zero(m)];
    prob[0] = 1.0;
    for (int k = 0; k < P; ++k) {  // the next bust takes place P - k
        const int place = P - 1 - k;
        double pay = place < int(payouts.size()) ? payouts[place] : 0.0;
        for (unsigned m = 0; m < M; ++m) {
            if (std::popcount(m) != k || prob[m] == 0.0) continue;
            double rem = std::max(total - isum[m], 1e-300);
            for (int j = 0; j < P; ++j) {
                if (m >> j & 1u) continue;
                double w = prob[m] * inv[j] / rem;
                eq[j] += w * pay;
                if (k + 1 < P) prob[m | (1u << j)] += w;
            }
        }
    }
    return eq;
}

std::vector<double> end_stacks(const std::vector<double>& start, const std::vector<double>& payoff) {
    std::vector<double> r(start.size());
    for (size_t j = 0; j < start.size(); ++j) {
        double after = start[j] + payoff[j];
        r[j] = after <= 0.5 ? start[j] * 1e-9 : after;
    }
    return r;
}

FieldIcm field_icm(const std::vector<double>& table, const std::vector<double>& others, const std::vector<double>& ladder,
                   int sims, uint64_t seed) {
    const int P = int(table.size());
    std::vector<int> live;
    for (int i = 0; i < P; ++i)
        if (table[i] > 0) live.push_back(i);
    const int n = int(live.size());
    // the others in bins by stack (sorted, equal counts), each bin at its mean stack
    std::vector<double> o;
    for (double x : others)
        if (x > 0) o.push_back(x);
    std::sort(o.begin(), o.end());
    const int B = std::min<int>(32, int(o.size()));
    std::vector<double> bs;
    std::vector<int> bc;
    for (int b = 0; b < B; ++b) {
        const size_t lo = o.size() * b / B, hi = o.size() * (b + 1) / B;
        if (hi <= lo) continue;
        bs.push_back(std::accumulate(o.begin() + lo, o.begin() + hi, 0.0) / double(hi - lo)), bc.push_back(int(hi - lo));
    }
    auto prize = [&](long place) { return place < long(ladder.size()) ? ladder[place] : 0.0; };  // 0-based
    FieldIcm r;
    r.field.assign(P, 0.0), r.pay.assign(P, 0.0);
    std::vector<double> at_rank(n, 0.0);
    if (bs.empty()) {  // no one else: the table is the field
        for (int k = 0; k < n; ++k) at_rank[k] = prize(k);
        std::vector<double> st;
        for (int i : live) st.push_back(table[i]);
        auto e = icm(st, std::vector<double>(at_rank.begin(), at_rank.end()));
        for (int k = 0; k < n; ++k) r.field[live[k]] = e[k];
    } else {
        std::mt19937_64 rng(seed);
        std::exponential_distribution<double> ex(1.0);
        std::uniform_real_distribution<double> un(0.0, 1.0);
        std::normal_distribution<double> nd(0.0, 1.0);
        std::vector<double> t(n);
        std::vector<int> ord(n);
        std::vector<std::pair<int, double>> big;
        for (int s = 0; s < sims; ++s) {
            for (int k = 0; k < n; ++k) t[k] = ex(rng) / table[live[k]];
            std::iota(ord.begin(), ord.end(), 0);
            std::sort(ord.begin(), ord.end(), [&](int a, int b) { return t[a] < t[b]; });
            for (int k = 0; k < n; ++k) {
                const int j = ord[k];
                // the others who draw earlier: a coin per player in bins of up to 8; the larger bins together,
                // one normal draw when their summed variance is over 9 (a sum of binomials is close to normal
                // there), else each bin from a Poisson on the rarer side (a binomial with little spread is close
                // to one), as exact binomial draws cost too much over a big field
                long place = k;
                double mu = 0, var = 0;
                big.clear();
                for (size_t b = 0; b < bs.size(); ++b) {
                    const double q = std::min(-std::expm1(-t[j] * bs[b]), 1.0);
                    if (q <= 0) continue;
                    if (bc[b] <= 8) {
                        for (int c = 0; c < bc[b]; ++c) place += un(rng) < q;
                    } else {
                        mu += bc[b] * q, var += bc[b] * q * (1 - q), big.push_back({bc[b], q});
                    }
                }
                if (var > 9) {
                    place += std::max(0L, std::lround(mu + std::sqrt(var) * nd(rng)));
                } else {
                    for (auto [c, q] : big) {
                        const double p = std::min(q, 1 - q);
                        const long x = p > 0 ? std::min<long>(c, std::poisson_distribution<long>(c * p)(rng)) : 0;
                        place += q <= 0.5 ? x : c - x;
                    }
                }
                const double v = prize(place);
                at_rank[k] += v, r.field[live[j]] += v;
            }
        }
        for (auto& x : at_rank) x /= sims;
        for (auto& x : r.field) x /= sims;
        for (int k = n - 2; k >= 0; --k) at_rank[k] = std::max(at_rank[k], at_rank[k + 1]);  // no sampling inversions
    }
    if (n == 0) return r;
    r.table_floor = at_rank[n - 1];
    double sum = 0;
    for (int k = 0; k < n; ++k) sum += at_rank[k] - r.table_floor;
    if (sum <= 0) {  // nothing between the table's places (no prize reachable): chips, winner takes all
        r.pay[0] = 1.0;
        return r;
    }
    r.table_scale = sum;
    for (int k = 0; k < n; ++k) r.pay[k] = (at_rank[k] - r.table_floor) / sum;
    return r;
}

}
