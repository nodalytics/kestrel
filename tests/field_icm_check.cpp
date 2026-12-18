// ICM over a multi-table tournament's field (icm.hpp field_icm), against a brute-force draw of the whole field's
// finishing order, and how well the table's own ICM on the derived payouts stands in for it.
//   kestrel_field_icm_check
#include <algorithm>
#include <chrono>
#include <cmath>
#include <cstdio>
#include <numeric>
#include <random>
#include <string>
#include <vector>

#include "kestrel/icm.hpp"

using namespace kestrel;

// a sanitizer build runs several times slower, so a time limit there measures the instrumentation, not Kestrel
#if defined(__SANITIZE_ADDRESS__) || defined(__SANITIZE_THREAD__)
constexpr bool timed = false;
#elif defined(__has_feature)
#if __has_feature(address_sanitizer) || __has_feature(thread_sanitizer)
constexpr bool timed = false;
#else
constexpr bool timed = true;
#endif
#else
constexpr bool timed = true;
#endif

static bool ok = true;
static void check(bool c, const std::string& what) {
    std::printf("  %s %s\n", c ? "ok  " : "FAIL", what.c_str());
    ok &= c;
}

// every player's expected prize: draw each player's exponential time with rate its stack, sort, pay the ladder
static std::vector<double> brute(const std::vector<double>& all, const std::vector<double>& ladder, int sims) {
    std::mt19937_64 rng(7);
    std::exponential_distribution<double> ex(1.0);
    const int N = int(all.size());
    std::vector<double> eq(N, 0.0), t(N);
    std::vector<int> ord(N);
    for (int s = 0; s < sims; ++s) {
        for (int i = 0; i < N; ++i) t[i] = ex(rng) / all[i];
        std::iota(ord.begin(), ord.end(), 0);
        std::sort(ord.begin(), ord.end(), [&](int a, int b) { return t[a] < t[b]; });
        for (int k = 0; k < N && k < int(ladder.size()); ++k) eq[ord[k]] += ladder[k];
    }
    for (auto& x : eq) x /= sims;
    return eq;
}

// the table's ICM on the derived payouts, put back in the ladder's money: what the networks are shown
static std::vector<double> table_view(const std::vector<double>& table, const FieldIcm& f) {
    auto e = icm(table, f.pay);
    for (auto& x : e) x = x * f.table_scale + f.table_floor;
    return e;
}

static std::vector<double> ladder_of(int paid) {  // a top-heavy ladder, shares of 1
    std::vector<double> l(paid);
    for (int k = 0; k < paid; ++k) l[k] = std::pow(k + 1.0, -0.9);
    const double s = std::accumulate(l.begin(), l.end(), 0.0);
    for (auto& x : l) x /= s;
    return l;
}

int main() {
    const std::vector<double> table = {1200, 3400, 800, 2500, 6100, 1900, 4200, 2900, 1500};
    {  // a final table: no one else, so the field is the table and its payouts are the ladder's
        const auto ladder = ladder_of(9);
        auto f = field_icm(table, {}, ladder);
        auto e = icm(table, ladder);
        double d = 0;
        for (int i = 0; i < 9; ++i) d = std::max(d, std::fabs(f.field[i] - e[i]));
        check(d < 1e-12, "a final table: field ICM is the table's ICM");
        auto v = table_view(table, f);
        d = 0;
        for (int i = 0; i < 9; ++i) d = std::max(d, std::fabs(v[i] - e[i]));
        check(d < 1e-12, "a final table: the derived payouts give the same equities");
    }
    {  // 36 players, 6 paid: field_icm (others one to a bin) against the brute force
        std::mt19937_64 rng(3);
        std::lognormal_distribution<double> ln(std::log(2500.0), 0.6);
        std::vector<double> others(27);
        for (auto& x : others) x = std::round(ln(rng));
        const auto ladder = ladder_of(6);
        auto f = field_icm(table, others, ladder, 200000);
        std::vector<double> all = table;
        all.insert(all.end(), others.begin(), others.end());
        auto b = brute(all, ladder, 400000);
        double d = 0;
        for (int i = 0; i < 9; ++i) d = std::max(d, std::fabs(f.field[i] - b[i]));
        std::printf("       36 players, 6 paid: the largest gap to the brute force %.5f (prizes sum to 1)\n", d);
        check(d < 0.002, "field ICM agrees with the brute force (36 players, 6 paid)");
    }
    {  // 300 players, 45 paid: the others in bins of about 9 (the normal and Poisson draws), against the brute force
        std::mt19937_64 rng(5);
        std::lognormal_distribution<double> ln(std::log(2500.0), 0.6);
        std::vector<double> others(291);
        for (auto& x : others) x = std::round(ln(rng));
        const auto ladder = ladder_of(45);
        auto f = field_icm(table, others, ladder, 100000);
        std::vector<double> all = table;
        all.insert(all.end(), others.begin(), others.end());
        auto b = brute(all, ladder, 100000);
        double d = 0, lo = 1e9, hi = -1e9;
        for (int i = 0; i < 9; ++i) d = std::max(d, std::fabs(f.field[i] - b[i])), lo = std::min(lo, b[i]), hi = std::max(hi, b[i]);
        std::printf("       300 players, 45 paid: the largest gap to the brute force %.5f, %.1f%% of the table's spread\n", d,
                    100 * d / (hi - lo));
        check(d < 0.05 * (hi - lo), "field ICM agrees with the brute force (300 players, binned)");
    }
    std::printf("       the table's ICM on the derived payouts against ICM over the field (in the ladder's money):\n");
    struct Case {
        const char* name;
        int players;
        int paid;
        double field_avg;
    };
    for (const Case& c : {Case{"45 players, 9 paid (two tables to the final)", 45, 9, 2700},
                          Case{"the bubble: 46 left, 45 paid", 46, 45, 2700},
                          Case{"early: 900 left, 135 paid", 900, 135, 2700},
                          Case{"deep: 60 left, 135 paid", 60, 135, 2700}}) {
        std::mt19937_64 rng(11);
        std::lognormal_distribution<double> ln(std::log(c.field_avg), 0.6);
        std::vector<double> others(c.players - 9);
        for (auto& x : others) x = std::round(ln(rng));
        // the bubble: the ladder pays 45 of 46, and the others are binned (field_icm's 32 bins)
        const auto ladder = ladder_of(c.paid);
        const auto t0 = std::chrono::steady_clock::now();
        auto f = field_icm(table, others, ladder);
        const double ms = std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - t0).count();
        auto v = table_view(table, f);
        // the error against the spread: how far each seat's equity is from the table's lowest, compared
        double lo = 1e9, hi = -1e9, err = 0;
        for (int i = 0; i < 9; ++i) lo = std::min(lo, f.field[i]), hi = std::max(hi, f.field[i]);
        for (int i = 0; i < 9; ++i) err = std::max(err, std::fabs(v[i] - f.field[i]));
        // chips: the share of the table's equity spread that is linear in chips (1 = chip EV)
        std::printf("       %-46s payouts %.2f %.2f %.2f .. %.2f; largest gap %.1f%% of the spread; %.0f ms\n", c.name,
                    f.pay[0], f.pay[1], f.pay[2], f.pay[8], 100 * err / std::max(hi - lo, 1e-12), ms);
        check(err < 0.10 * (hi - lo), std::string(c.name) + ": the table's view within 10% of the spread");
        if (timed) check(ms < 250, std::string(c.name) + ": under 250 ms");
    }
    {  // early in a big field chips are close to money: the table's payouts lean to the winner of the table
        std::vector<double> others(4000 - 9, 2700);
        auto f = field_icm(table, others, ladder_of(600));
        std::printf("       4,000 left, 600 paid: payouts %.2f %.2f %.2f .. %.2f\n", f.pay[0], f.pay[1], f.pay[2], f.pay[8]);
        check(f.pay[0] > f.pay[1] && f.pay[1] > f.pay[8], "4,000 left: the payouts fall with the table place");
    }
    std::printf("%s\n", ok ? "PASS" : "FAIL");
    return ok ? 0 : 1;
}
