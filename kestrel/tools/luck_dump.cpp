// Heads-up log lines for comparing the Rust port's luck estimate with the C++ (kestrel/rust/src/bin/luck_check.rs):
//   kestrel_luck_dump --make N --out LINES.json    random complete hands (folds, showdowns, all-ins), some malformed
//   kestrel_luck_dump --lines LINES.json --dump OUT.json    luck_hand on every line, then luck_estimate on the lot
#include <cstdio>
#include <fstream>
#include <map>
#include <string>
#include <vector>

#include <nlohmann/json.hpp>

#include "kestrel/headsup.hpp"
#include "kestrel/luck.hpp"

using namespace kestrel;
using json = nlohmann::json;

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
};

constexpr int64_t kBig = 100, kStack = 20000;

// one complete random hand as an ACPC action string; reached: the last street dealt (3 at a showdown)
std::string hand(Mix& r, int& reached, bool& folded) {
    int64_t prev[2] = {0, 0};
    std::string a;
    folded = false;
    for (int si = 0; si < 4; ++si) {
        reached = si;
        if (si > 0) a += "/";
        int64_t street[2] = {si == 0 ? kBig : 0, si == 0 ? kBig / 2 : 0}, last = si == 0 ? kBig : 0, raise = kBig;
        int actor = si == 0 ? 1 : 0, n = 0;
        if (prev[0] >= kStack || prev[1] >= kStack) continue;  // all in: the rest is dealt without betting
        for (;;) {
            const int64_t max_to = kStack - prev[actor];
            const bool facing = street[actor] < last;
            const int64_t min_to = std::min(last + raise, max_to);
            const bool can_raise = min_to <= max_to && max_to > last && max_to > street[actor];
            const int u = r.below(100);
            if (facing && u < 8) {
                a += "f";
                folded = true;
                return a;
            }
            if (!can_raise || u < 55) {
                a += facing ? "c" : "k";
                street[actor] = last;
                ++n;
                if (!(si == 0 && n == 1 && facing) && (facing || n >= 2)) break;
            } else {
                int64_t pot = prev[0] + prev[1] + street[0] + street[1];
                int64_t to = r.below(6) == 0 ? max_to : last + pot * (1 + r.below(8)) / 4 + r.below(3) * 7;
                to = std::clamp(to, min_to, max_to);
                a += "b" + std::to_string(to);
                raise = std::max(raise, to - last);
                last = to, street[actor] = to;
                ++n;
            }
            actor = 1 - actor;
        }
        prev[0] += street[0], prev[1] += street[1];
    }
    return a;
}

json make(int count) {
    Mix r{5};
    json out = json::array();
    const int at[] = {0, 3, 4, 5};
    for (int v = 0; v < count; ++v) {
        int reached = 0;
        bool folded = false;
        std::string a = hand(r, reached, folded);
        std::vector<int> deck(52);
        for (int k = 0; k < 52; ++k) deck[k] = k;
        for (int k = 0; k < 9; ++k) std::swap(deck[k], deck[k + r.below(52 - k)]);
        int nb = folded ? at[reached] : 5;
        if (r.below(10) == 0) nb = 5;  // the whole board shown though the hand ended earlier
        json j;
        j["action"] = a;
        j["pos"] = r.below(2);
        j["hole"] = {card_str(deck[0]), card_str(deck[1])};
        j[v % 4 == 3 ? "slumbot_hole" : "their_hole"] = {card_str(deck[2]), card_str(deck[3])};
        j["board"] = json::array();
        for (int k = 0; k < nb; ++k) j["board"].push_back(card_str(deck[4 + k]));
        if (v % 4 == 3) j["winnings_chips"] = int64_t(r.below(40001)) - 20000;
        else j["result_bb"] = (double(r.below(40001)) - 20000.0) / 100.0;
        switch (v % 23) {  // lines that do not hold together
            case 5: j.erase("their_hole"); break;
            case 7: j["pos"] = 2; break;
            case 11: j["hole"][1] = j["board"].empty() ? j["hole"][0] : j["board"][0]; break;
            case 13: j["hole"][0] = "Xx"; break;  // a bad card: throws
            case 17: j["action"] = "b200q"; break;  // a bad action: throws
            case 19: j["pos"] = 1.5; break;
        }
        out.push_back(j);
    }
    return out;
}

}  // namespace

int main(int argc, char** argv) {
    std::map<std::string, std::string> arg;
    for (int k = 1; k + 1 < argc; k += 2) arg[argv[k]] = argv[k + 1];
    if (arg.count("--make")) {
        std::ofstream(arg["--out"]) << make(std::stoi(arg["--make"])).dump(1) << "\n";
        return 0;
    }
    if (!arg.count("--lines") || !arg.count("--dump")) {
        std::fprintf(stderr, "usage: kestrel_luck_dump --make N --out F | --lines F --dump OUT\n");
        return 2;
    }
    json lines = json::parse(std::ifstream(arg["--lines"])), out = json::object(), per = json::array();
    std::vector<LuckHand> got;
    for (auto& l : lines) {
        json o;
        try {
            LuckHand h;
            bool ok = luck_hand(l, kBig, kStack, h);
            o["ok"] = ok;
            if (ok) {
                o["raw"] = h.raw, o["adjusted"] = h.adjusted, o["pre"] = h.pre, o["board"] = h.board;
                o["pos"] = h.pos, o["allin"] = h.allin;
                got.push_back(h);
            }
        } catch (const std::exception& e) {
            o["throw"] = e.what();
        }
        per.push_back(o);
    }
    out["hands"] = per;
    out["estimate"] = luck_estimate(got).to_json();
    out["estimate_seed7"] = luck_estimate(got, 7).to_json();
    std::ofstream(arg["--dump"]) << out.dump(1) << "\n";
    std::printf("read %zu lines, %zu hands\n", lines.size(), got.size());
    return 0;
}
