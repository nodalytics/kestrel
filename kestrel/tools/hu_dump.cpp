// Heads-up spots for comparing the Rust port with the C++ (kestrel/rust/src/bin/hu_check.rs reads the same files):
//   kestrel_hu_dump --make N --out SPOTS.json       random ACPC hands (blinds 50/100, 200 bb), each with its settings
//   kestrel_hu_dump --pack DIR --spots SPOTS.json --dump OUT.json [--texassolver BIN --resources DIR]   decide them
// The settings vary: deterministic or salted off-tree mappings, rounding, purification, the defence floor, and river
// re-solves with and without the floor on top.
#include <chrono>
#include <cstdio>
#include <fstream>
#include <map>
#include <string>
#include <vector>

#include <nlohmann/json.hpp>

#include "kestrel/headsup.hpp"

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
    double unit() { return double(next() >> 11) * 0x1.0p-53; }
};

constexpr int64_t kBig = 100, kStack = 20000;

// one random hand up to a decision on street `target` after `acts` actions there: the ACPC action string and the
// seat to act, or false when the hand ended or went all in first
bool play(Mix& r, int target, int acts, std::string& out, int& pos) {
    int64_t prev[2] = {0, 0};
    for (int si = 0; si <= target; ++si) {
        int64_t street[2], last, raise = kBig;
        int actor, n = 0;
        if (si == 0) street[0] = kBig, street[1] = kBig / 2, actor = 1, last = kBig;
        else street[0] = street[1] = 0, actor = 0, last = 0, out += "/";
        for (;;) {
            if (si == target && n == acts) break;
            const int64_t max_to = kStack - prev[actor];
            if (max_to <= street[actor]) return false;  // all in
            const bool facing = street[actor] < last;
            const int64_t min_to = std::min(last + raise, max_to);
            const bool can_raise = min_to <= max_to && max_to > last;
            int u = r.below(100);
            if (facing && u < 6) return false;  // a fold ends the hand
            if (!can_raise || (facing ? u < 55 : u < 50)) {
                out += facing ? "c" : "k";
                street[actor] = last;
                ++n;
                const bool closes = facing ? !(si == 0 && n == 1) : n >= 2;
                if (si == 0 && n == 1 && facing) {  // the small blind limps: the big blind still has its option
                } else if (closes) {
                    if (si == target) return false;
                    break;
                }
            } else {
                const double pot = double(prev[0] + prev[1] + street[0] + street[1]);
                static const double fr[] = {0.33, 0.5, 0.75, 1.0, 1.5, 2.0};
                double f = r.below(3) == 0 ? 0.1 + 3.0 * r.unit() : fr[r.below(6)];
                int64_t to = last + int64_t(f * (pot + double(last - street[actor])));
                if (r.below(12) == 0) to = max_to;
                if (r.below(10) == 0) to += r.below(97);  // an odd amount
                to = std::clamp(to, min_to, max_to);
                out += "b" + std::to_string(to);
                raise = std::max(raise, to - last);
                last = to, street[actor] = to;
                ++n;
            }
            actor = 1 - actor;
        }
        if (si == target) {
            pos = actor;
            return kStack - prev[actor] > street[actor];
        }
        prev[0] += street[0], prev[1] += street[1];
    }
    return false;
}

// the ACPC codec's spot() (connectors/src/codec_acpc.cpp), here so this tool needs only the core
bool to_spot(const std::string& a, int pos, const std::vector<int>& hole, const std::vector<int>& board, HUSpot& s) {
    std::vector<std::vector<std::pair<char, int64_t>>> st(1);
    for (size_t k = 0; k < a.size();) {
        if (a[k] == '/') st.emplace_back(), ++k;
        else if (a[k] == 'b') {
            size_t j = k + 1;
            while (j < a.size() && std::isdigit(static_cast<unsigned char>(a[j]))) ++j;
            st.back().push_back({'b', std::stoll(a.substr(k + 1, j - k - 1))});
            k = j;
        } else st.back().push_back({a[k], 0}), ++k;
    }
    s = HUSpot{};
    int64_t prev[2] = {0, 0}, street[2] = {0, 0}, last = 0, raise_size = kBig;
    int actor = 1;
    for (size_t si = 0; si < st.size(); ++si) {
        if (si == 0) street[0] = kBig, street[1] = kBig / 2, actor = 1, last = kBig, raise_size = kBig;
        else street[0] = street[1] = 0, actor = 0, last = 0, raise_size = kBig;
        s.streets.emplace_back();
        for (auto [kind, to] : st[si]) {
            s.streets.back().push_back({1 - actor, kind, to});
            if (kind == 'b') raise_size = std::max(raise_size, to - last), last = to, street[actor] = to;
            else if (kind == 'c') street[actor] = last;
            actor = 1 - actor;
        }
        if (si + 1 < st.size())
            for (int p = 0; p < 2; ++p) prev[p] += street[p];
    }
    if (actor != pos) return false;
    int64_t max_to = kStack - prev[pos];
    s.pot = prev[0] + prev[1] + street[0] + street[1];
    s.my_bet = street[pos], s.their_bet = street[1 - pos];
    s.my_stack = kStack - prev[pos] - street[pos], s.their_stack = kStack - prev[1 - pos] - street[1 - pos];
    s.me = 1 - pos;
    s.min_to = std::min(last + raise_size, max_to);
    s.max_to = max_to;
    s.facing = street[pos] < last;
    s.can_raise = s.min_to <= s.max_to && s.max_to > last;
    s.hole = {hole[0], hole[1]};
    s.board = board;
    return true;
}

json make(int count) {
    Mix r{11};
    json out = json::array();
    const int want_board[] = {0, 3, 4, 5};
    while (int(out.size()) < count) {
        const int v = int(out.size());
        const int target = v % 4, acts = r.below(4);
        std::string a;
        int pos = 0;
        if (!play(r, target, acts, a, pos)) continue;
        std::vector<int> deck(52);
        for (int k = 0; k < 52; ++k) deck[k] = k;
        for (int k = 0; k < 7; ++k) std::swap(deck[k], deck[k + r.below(52 - k)]);
        std::vector<int> hole{deck[0], deck[1]}, board(deck.begin() + 2, deck.begin() + 2 + want_board[target]);
        HUSpot s;
        if (!to_spot(a, pos, hole, board, s)) continue;
        json j;
        j["acpc"] = a;
        j["streets"] = json::array();
        for (auto& st : s.streets) {
            json x = json::array();
            for (auto& h : st) x.push_back({h.player, std::string(1, h.kind), h.to});
            j["streets"].push_back(x);
        }
        j["me"] = s.me, j["hole"] = {s.hole[0], s.hole[1]}, j["board"] = s.board;
        j["min_to"] = s.min_to, j["max_to"] = s.max_to, j["can_raise"] = s.can_raise, j["facing"] = s.facing;
        j["pot"] = s.pot, j["my_bet"] = s.my_bet, j["their_bet"] = s.their_bet;
        j["my_stack"] = s.my_stack, j["their_stack"] = s.their_stack;
        json c;
        c["engine"] = v % 3;  // purify / floor_from: 0.05/0.9, 0.0/0.5, 0.15/0 (no floor)
        c["det"] = v % 5 == 0;
        c["salt"] = r.next();
        c["round_to"] = v % 7 == 0 ? 25 : 0;
        c["resolve"] = target == 3 && v % 3 != 2 && r.below(3) == 0 ? 20 + 10 * r.below(2) : 0;
        c["min_reach"] = r.below(2) ? 0.02 : 0.05;
        c["resolve_floor"] = r.below(2) == 0;
        c["ts"] = v % 8 == 2 || v % 8 == 3;  // TexasSolver (with --texassolver): half the turn and river spots
        j["_cfg"] = c;
        out.push_back(j);
    }
    return out;
}

HUSpot read_spot(const json& j) {
    HUSpot s;
    for (auto& st : j["streets"]) {
        s.streets.emplace_back();
        for (auto& h : st) s.streets.back().push_back({h[0].get<int>(), h[1].get<std::string>()[0], h[2].get<int64_t>()});
    }
    s.me = j["me"], s.hole = {j["hole"][0].get<int>(), j["hole"][1].get<int>()};
    s.board = j["board"].get<std::vector<int>>();
    s.min_to = j["min_to"], s.max_to = j["max_to"], s.can_raise = j["can_raise"], s.facing = j["facing"];
    s.pot = j["pot"], s.my_bet = j["my_bet"], s.their_bet = j["their_bet"];
    s.my_stack = j["my_stack"], s.their_stack = j["their_stack"];
    return s;
}

}  // namespace

int main(int argc, char** argv) {
    std::map<std::string, std::string> arg;
    for (int k = 1; k + 1 < argc; k += 2) arg[argv[k]] = argv[k + 1];
    if (arg.count("--make")) {
        std::ofstream(arg["--out"]) << make(std::stoi(arg["--make"])).dump(1) << "\n";
        return 0;
    }
    if (!arg.count("--pack") || !arg.count("--spots") || !arg.count("--dump")) {
        std::fprintf(stderr, "usage: kestrel_hu_dump --make N --out F | --pack DIR --spots F --dump OUT\n");
        return 2;
    }
    std::vector<std::unique_ptr<HUBlueprint>> eng;
    eng.emplace_back(new HUBlueprint(arg["--pack"], 0.05, 0.9));
    eng.emplace_back(new HUBlueprint(arg["--pack"], 0.0, 0.5));
    eng.emplace_back(new HUBlueprint(arg["--pack"], 0.15, 0.0));
    eng.emplace_back(new HUBlueprint(arg["--pack"], 0.05, 0.9));
    if (arg.count("--texassolver")) {
        TexasSolverConfig ts;  // one thread and few iterations: the solver's own threads would make it vary run to run
        ts.bin = arg["--texassolver"], ts.resources = arg["--resources"];
        ts.threads = 1, ts.river_iters = 30, ts.turn_iters = 10, ts.timeout_s = 120;
        eng[3]->set_texassolver(ts);
    }
    json spots = json::parse(std::ifstream(arg["--spots"])), out = json::array();
    FILE* times = arg.count("--times") ? std::fopen(arg["--times"].c_str(), "w") : nullptr;  // seconds per spot
    for (auto& j : spots) {
        const json& c = j["_cfg"];
        const bool ts = arg.count("--texassolver") && c.value("ts", false);
        HUBlueprint& bp = *eng[ts ? 3 : c["engine"].get<int>()];
        bp.set_salt(c["salt"].get<uint64_t>());
        bp.set_resolve(c["resolve"].get<int>(), c["min_reach"].get<double>());
        bp.set_resolve_floor(c["resolve_floor"].get<bool>());
        const auto t0 = std::chrono::steady_clock::now();
        HUAnswer a = bp.decide(read_spot(j), c["det"].get<bool>(), c["round_to"].get<int64_t>());
        if (times) std::fprintf(times, "%.6f\n", std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count());
        json o;
        o["on_tree"] = a.on_tree, o["node"] = a.node, o["bucket"] = a.bucket;
        o["floored"] = a.floored, o["resolved"] = a.resolved, o["strategy"] = a.strategy;
        o["options"] = json::array();
        for (auto& x : a.options) o["options"].push_back({std::string(1, x.kind), x.to, x.prob, x.label});
        out.push_back(o);
    }
    std::ofstream(arg["--dump"]) << out.dump(1) << "\n";
    std::printf("decided %zu spots\n", out.size());
    return 0;
}
