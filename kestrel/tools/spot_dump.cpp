// The C++ side of the Rust port's spot checks. --make writes random platform spots (2-9 players, chips at several
// scales, antes, chip and prize tournaments, multi-table fields, knockouts, reads, translated sizes, broken spots); then
// each side decides every spot (ninemax_decide here, rust/src/bin/spot_check.rs there) and writes the advice, compared
// by tools/compare_json.py.
//   kestrel_spot_dump --make N [--search-every K] --out SPOTS.json   (K: every K-th spot searched; 0 none)
//   kestrel_spot_dump --model DIR --pack DIR --spots SPOTS.json --dump OUT.json
#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <fstream>
#include <string>
#include <vector>

#include <nlohmann/json.hpp>

#include "kestrel/buckets.hpp"
#include "kestrel/headsup.hpp"
#include "kestrel/net.hpp"
#include "kestrel/ninemax_search.hpp"
#include "kestrel/ninemax_spot.hpp"
#include "kestrel/table.hpp"

using namespace kestrel;
using nlohmann::json;

namespace {

struct Mix {
    uint64_t x;
    uint64_t next() {
        uint64_t z = (x += 0x9e3779b97f4a7c15ull);
        z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ull;
        z = (z ^ (z >> 27)) * 0x94d049bb133111ebull;
        return z ^ (z >> 31);
    }
    int below(int n) { return int(next() % uint64_t(n)); }
    double unit() { return double(next() >> 11) / 9007199254740992.0; }
};

json make_spots(int want, int search_every) {
    Mix r{7};
    json out = json::array();
    const double scales[] = {40, 100, 1, 250, 2.5};
    const double prizes[9] = {0.30, 0.20, 0.145, 0.105, 0.08, 0.065, 0.05, 0.035, 0.02};
    const Menu menu = Menu::named("medium");
    for (int h = 0; int(out.size()) < want; ++h) {
        const int n = 2 + h % 8, b = r.below(n);
        const double cb = scales[h % 5];
        json players = json::array();
        for (int k = 0; k < n; ++k) {
            double stack = cb * (1 + r.below(70)) + (h % 3 == 0 ? double(r.below(1000)) / 1000 * cb : 0);
            json p = {{"id", "p" + std::to_string(k)}, {"stack", stack}};
            if ((h / 2) % 6 == 4) p["bounty"] = 0.01 * (1 + r.below(30));
            players.push_back(p);
        }
        json base = {{"players", players}, {"button", "p" + std::to_string(b)}, {"sb", cb / 2}, {"bb", cb}};
        if (h % 4 == 1) base["ante"] = cb;
        if (h % 4 == 2) base["ante"] = cb / 8, base["ante_each"] = true;
        switch ((h / 2) % 6) {
            case 0: break;
            case 1: case 4: base["payouts"] = std::vector<double>(prizes, prizes + n); break;
            case 2: {
                double tot = 0;
                for (auto& p : players) tot += p["stack"].get<double>();
                base["payouts"] = std::vector<double>(prizes, prizes + 9);
                base["players_left"] = n + 30, base["average_stack"] = 1.1 * tot / n;
                break;
            }
            case 3: {
                std::vector<double> fs;
                for (auto& p : players) fs.push_back(p["stack"].get<double>());
                for (int k = 0; k < 15; ++k) fs.push_back(cb * (1 + r.below(80)));
                base["field_stacks"] = fs, base["payouts"] = std::vector<double>(prizes, prizes + 9);
                break;
            }
            case 5: base["players_left"] = n + 200, base["payouts"] = std::vector<double>(prizes, prizes + 9); break;
        }
        if (h % 7 == 3) {
            for (int k = 0; k < n; ++k) {
                const std::string id = "p" + std::to_string(k);
                base["shove_rates"][id] = r.unit() * 0.6;
                base["aggression"][id] = r.unit() * 0.5;
                base["open_bet"][id] = r.unit() * 0.9;
            }
        }
        // the table as ninemax_decide replays it, to choose legal moves and say them in platform chips
        std::vector<int> who(9, -1);
        if (n == 2) who[0] = b, who[1] = (b + 1) % n;
        else {
            who[0] = (b + 1) % n, who[1] = (b + 2) % n;
            for (int k = 0; k < n - 2; ++k) who[9 - (n - 2) + k] = (b + 3 + k) % n;
        }
        const double scale = double(BB) / cb;
        std::vector<int64_t> stacks(9, 0);
        for (int s = 0; s < 9; ++s)
            if (who[s] >= 0) stacks[s] = std::max<int64_t>(1, int64_t(std::ceil(players[who[s]]["stack"].get<double>() * scale - 1e-6)));
        Rules rules;
        rules.ante_bb = base.value("ante", 0.0) / cb;
        if (base.value("ante_each", false)) {
            rules.ante_bb = 0;
            const int64_t ante = std::llround(base["ante"].get<double>() * scale);
            for (auto& st : stacks)
                if (st > 0) {
                    int64_t paid = std::min(ante, st - 1);
                    st -= paid, rules.extra_dead += paid;
                }
        }
        rules.open_limp = true, rules.short_stacks = true;
        Table T(stacks, menu, rules);
        std::vector<int> deck(52);
        for (int k = 0; k < 52; ++k) deck[k] = k;
        for (int k = 51; k > 0; --k) std::swap(deck[k], deck[r.below(k + 1)]);
        const int nb[4] = {0, 3, 4, 5};
        std::vector<int64_t> bs(9, 0);
        int cur = 0;
        json actions = json::array();
        for (int dec = 0; !T.done() && dec < 14 && int(out.size()) < want; ++dec) {
            if (T.street() != cur) bs = T.contrib, cur = T.street();
            const int i = T.actor(), st = T.street();
            json sp = base;
            sp["me"] = "p" + std::to_string(who[i]);
            sp["hole"] = {card_str(deck[2 * i]), card_str(deck[2 * i + 1])};
            sp["board"] = json::array();
            for (int k = 0; k < nb[st]; ++k) sp["board"].push_back(card_str(deck[20 + k]));
            sp["actions"] = actions;
            if (search_every > 0 && out.size() % search_every == 0) {  // search, in several settings
                const int v = int(out.size() / search_every);
                sp["_search"] = {{"samples", v % 3 == 0 ? 128 : 64}, {"robust", v % 2 == 1}, {"oversample", v % 4 == 2 ? 2 : 1},
                                 {"crn", v % 7 != 3}, {"seed", 1 + v % 5}, {"rollout_seed", v % 6 == 4 ? 99 : 0},
                                 {"exploit_weight", v % 3 == 1 ? 0.3 : 0.0}};
                if (v % 3 == 1)
                    for (int k = 0; k < n; ++k)
                        sp["exploit"]["p" + std::to_string(k)] = {{"fold", 0.5 + r.unit()}, {"call", 0.5 + r.unit()},
                                                                   {"raise", 0.5 + r.unit()}};
            }
            out.push_back(sp);
            std::vector<float> t;
            auto L = T.legal(&t);
            json a = {{"player", "p" + std::to_string(who[i])}};
            if (r.below(3) == 0) a["street"] = st;
            const int u = r.below(100);
            if (u < 18 && L[0]) a["kind"] = "fold", T.step(0);
            else if (u < 55 || T.menu().A < 3) a["kind"] = T.bet > T.contrib[i] ? "call" : "check", T.step(1);
            else {
                std::vector<int> sizes;
                for (int k = 0; k < T.menu().S; ++k)
                    if (L[2 + k]) sizes.push_back(k);
                int64_t total = T.avail[i];
                if (u < 88 && !sizes.empty()) {
                    total = int64_t(t[sizes[r.below(int(sizes.size()))]]);
                    if (r.below(3) == 0) total = std::min(T.avail[i] - 1, total + 1 + r.below(int(total / 3 + 1)));
                }
                a["kind"] = total >= T.avail[i] ? (r.below(2) ? "allin" : "raise") : (T.bet > bs[i] ? "raise" : "bet");
                const int how = r.below(4);
                if (how == 0) a["add"] = double(total - T.contrib[i]) / scale;
                else if (how == 1) a["left"] = double(T.avail[i] - total) / scale;
                else a["to"] = double(total - bs[i]) / scale;
                T.step_to(total);
            }
            actions.push_back(a);
        }
    }
    // broken spots: the errors must be the same
    for (int k = 0; k < 6 && k < int(out.size()); ++k) {
        json sp = out[k * 7];
        if (k == 0) sp["hole"][0] = "Xx";
        if (k == 1) sp["button"] = "nobody";
        if (k == 2) sp["me"] = sp["players"][0]["id"].get<std::string>() == sp["me"].get<std::string>() ? "p1" : "p0";
        if (k == 3) sp["board"] = {"As", "As", "Kd"};
        if (k == 4) sp["actions"].push_back({{"player", "p0"}, {"kind", "dance"}});
        if (k == 5) sp["bb"] = 0;
        out.push_back(sp);
    }
    return out;
}

}  // namespace

int main(int argc, char** argv) {
    std::string model, pack, spots, out;
    int make = 0, search_every = 0;
    for (int k = 1; k + 1 < argc; k += 2) {
        const std::string a = argv[k], v = argv[k + 1];
        if (a == "--model") model = v;
        else if (a == "--pack") pack = v;
        else if (a == "--spots") spots = v;
        else if (a == "--dump" || a == "--out") out = v;
        else if (a == "--make") make = std::stoi(v);
        else if (a == "--search-every") search_every = std::stoi(v);
    }
    if (make > 0) {
        std::ofstream(out) << make_spots(make, search_every).dump(1);
        return 0;
    }
    buckets_init(pack);
    const Net net(model);
    std::ifstream sf(spots);
    const json S = json::parse(sf);
    json res = json::array();
    for (auto& j : S) {
        try {
            SearchConfig sc;
            const bool search = j.contains("_search");
            if (search) {
                const json& c = j["_search"];
                sc.samples = c.value("samples", sc.samples), sc.oversample = c.value("oversample", 1);
                sc.robust = c.value("robust", false), sc.crn = c.value("crn", true);
                sc.exploit_weight = c.value("exploit_weight", 0.0);
                sc.seed = c.value("seed", uint64_t(1)), sc.rollout_seed = c.value("rollout_seed", uint64_t(0));
            }
            auto adv = ninemax_decide(net, NMSpot::from_json(j), search ? &sc : nullptr);
            res.push_back({{"advice", adv.to_json()}, {"embedding", adv.embedding}});
        } catch (const std::exception& e) {
            res.push_back({{"throw", e.what()}});
        }
    }
    std::ofstream(out) << res.dump(1);
    std::printf("decided %zu spots\n", S.size());
    return 0;
}
