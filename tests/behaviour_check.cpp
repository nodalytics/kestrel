// The collusion detector (behaviour.hpp) on synthetic tables: a planted pair that never bets into each other and
// folds to each other's bets must be flagged, and nobody when nothing is planted. Players bet at their own rates,
// some loose, some tight, so the detector has styles to account for (a one-way style is not collusion), and the
// order of play rotates as a button does (a fixed order is an interaction that main effects cannot hold).
//   kestrel_behaviour_check [--hands 4000]
#include <algorithm>
#include <cstdio>
#include <random>
#include <string>
#include <vector>

#include "kestrel/behaviour.hpp"

using nlohmann::json;
using namespace kestrel;

static std::vector<json> deal(int hands, bool planted, unsigned seed) {
    std::mt19937 rng(seed);
    std::uniform_real_distribution<double> u(0, 1);
    const int K = 8;
    const double bet_rate[K] = {0.15, 0.35, 0.25, 0.25, 0.10, 0.45, 0.20, 0.30};   // each player's own aggression
    const double fold_rate[K] = {0.50, 0.30, 0.40, 0.40, 0.65, 0.25, 0.45, 0.35};  // and folding to a bet
    auto name = [](int k) { return "p" + std::to_string(k); };
    auto allies = [&](int a, int b) { return planted && ((a == 2 && b == 3) || (a == 3 && b == 2)); };
    std::vector<json> out;
    for (int h = 0; h < hands; ++h) {
        std::vector<int> seat;
        for (int k = 0; k < K; ++k)
            if (u(rng) < 0.75) seat.push_back(k);
        if (seat.size() < 3) continue;
        std::rotate(seat.begin(), seat.begin() + int(rng() % seat.size()), seat.end());  // the button moves round
        json t = {{"me", "kestrel"}, {"players", json::array({"kestrel"})}, {"actions", json::array()}};
        for (int k : seat) t["players"].push_back(name(k));
        std::vector<int> live = seat;
        for (int street = 1; street <= 3 && live.size() > 1; ++street) {
            int bettor = -1;
            std::vector<int> next;
            for (int k : live) {
                if (bettor < 0) {
                    bool partner_in = false;
                    for (int o : live) partner_in |= allies(k, o);
                    const bool bet = !partner_in && u(rng) < bet_rate[k];
                    t["actions"].push_back({name(k), street, bet ? "bet" : "check"});
                    if (bet) bettor = k;
                    next.push_back(k);
                } else {
                    const bool fold = allies(k, bettor) ? u(rng) < 0.9 : u(rng) < fold_rate[k];
                    t["actions"].push_back({name(k), street, fold ? "fold" : "call"});
                    if (!fold) next.push_back(k);
                }
            }
            live = next;
        }
        out.push_back(t);
    }
    return out;
}

int main(int argc, char** argv) {
    int hands = 4000;
    for (int k = 1; k + 1 < argc; ++k)
        if (std::string(argv[k]) == "--hands") hands = std::stoi(argv[++k]);
    bool ok = true;
    for (bool planted : {true, false}) {
        for (unsigned seed : {1u, 2u, 3u}) {
            auto pairs = soft_play(deal(hands, planted, seed), "kestrel");
            std::vector<std::string> flagged;
            for (auto& r : pairs)
                if (r.holm < 0.05) flagged.push_back(r.a + " + " + r.b);
            const bool want = planted ? (flagged.size() == 1 && flagged[0] == "p2 + p3") : flagged.empty();
            std::printf("  %s %s seed %u: %zu flagged%s%s\n", want ? "ok  " : "FAIL", planted ? "planted" : "null   ",
                        seed, flagged.size(), flagged.empty() ? "" : " (", flagged.empty() ? "" : (flagged[0] + ")").c_str());
            if (!want)
                for (auto& r : pairs)
                    if (r.holm < 0.05)
                        std::printf("       %s + %s: z_aggression %+.2f z_fold %+.2f (n %d, nf %d)\n", r.a.c_str(), r.b.c_str(),
                                    r.z_aggression, r.z_fold, r.n, r.nf);
            ok &= want;
        }
    }
    std::printf("%s\n", ok ? "PASS" : "FAIL");
    return ok ? 0 : 1;
}
