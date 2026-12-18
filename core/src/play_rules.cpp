#include "kestrel/play_rules.hpp"

#include <algorithm>
#include <cmath>
#include <cstring>
#include <stdexcept>

#include <nlohmann/json.hpp>

namespace kestrel {

namespace {

// every move goes to slot
void only(std::vector<float>& p, int slot) {
    std::fill(p.begin(), p.end(), 0.0f);
    p[slot] = 1.0f;
}

// never play slot: its probability goes to `to` (or, to < 0, is spread over the others in proportion); unchanged if
// nothing would be left (pro_rules.py _no)
void never(std::vector<float>& p, int slot, int to) {
    std::vector<float> q = p;
    const float moved = q[slot];
    q[slot] = 0.0f;
    if (to >= 0) q[to] += moved;
    double s = 0;
    for (float x : q) s += x;
    if (s <= 0) return;
    for (size_t a = 0; a < q.size(); ++a) p[a] = float(q[a] / s);
}

// the pro's five rules before fold_3way_pro (play_rules.hpp; research/scripts/pro_rules.py apply, in its order)
void pro_rules(const Table& T, int me, int hi, int lo, std::vector<float>& p) {
    std::vector<float> t;
    const auto L = T.legal(&t);
    const int A = int(p.size()), S = T.menu().S;
    const bool pair = hi == lo;
    int live = 0, button = 0;
    for (int j = 0; j < int(T.folded.size()); ++j) {
        if (!T.seated[j]) continue;
        button = j;  // the button sits last
        live += !T.folded[j];
    }
    bool any_raise = false;
    for (int k = 0; k < S; ++k) any_raise |= L[2 + k] != 0;
    const bool first_in = T.pre_raises == 0 && T.bet == BB && me >= 2;
    const double stack_bb = double(T.avail[me] + T.contrib[me]) / double(BB);  // as pro_rules.py measures it
    if (me == 1 && T.pre_raises == 1 && live == 2 && T.bet <= BB * 5 / 2 && L[0]) never(p, 0, 1);  // bb_defend
    if (first_in && me < button - 1 && any_raise && ((pair && hi >= 6) || (hi == 12 && lo >= 10)))
        never(p, 0, -1);  // mp_open
    if (first_in && me == button && any_raise) {  // btn_steal: the raise nearest 2bb
        int best = -1;
        for (int k = 0; k < S; ++k)
            if (L[2 + k] && (best < 0 || std::fabs(t[k] - 2.0f * BB) < std::fabs(t[best] - 2.0f * BB))) best = k;
        only(p, 2 + best);
    }
    if (T.pre_raises >= 1 && T.bet <= 3 * BB && pair && hi >= 3 && hi <= 8 && stack_bb >= 20 && L[1]) only(p, 1);  // set_mine
    if (me == 1 && T.pre_raises >= 1 && stack_bb >= 15 && L[1]) never(p, A - 1, 1);  // bb_no_shove
}

}  // namespace

void apply_play_rules(const Table& T, int me, int hole0, int hole1, std::vector<float>& p, bool pro) {
    // purify: drop moves under kPurify and renormalise (unless that would drop every move)
    double kept = 0;
    for (float x : p) kept += x >= kPurify ? x : 0.0;
    if (kept > 0)
        for (float& x : p) x = x >= kPurify ? float(x / kept) : 0.0f;
    const int hi = std::max(hole0, hole1) >> 2, lo = std::min(hole0, hole1) >> 2;
    if (pro && T.street() == 0) pro_rules(T, me, hi, lo, p);
    // fold_3way: a raised pot before the flop that two or more others are already in (the raiser and a caller, or
    // more): fold unless premium. Only when folding is legal (there is something to call).
    if (T.street() != 0 || T.pre_raises < 1 || T.bet <= T.contrib[me]) return;
    int others = 0;
    for (int j = 0; j < int(T.folded.size()); ++j)
        if (j != me && T.seated[j] && !T.folded[j] && T.contrib[j] == T.bet) ++others;
    if (others < 2) return;
    const bool premium = (hi == lo && hi >= (pro ? 10 : 9)) || (hi == 12 && lo == 11);  // JJ+ (pro: QQ+), AK
    if (premium) return;
    std::fill(p.begin(), p.end(), 0.0f);
    p[0] = 1.0f;
}

double shove_rate(int64_t shoves, int64_t hands) {
    if (hands < kShoveMinHands) return -1;
    return (double(shoves) + kShovePrior * kShovePriorHands) / (double(hands) + kShovePriorHands);
}

double shove_call_threshold(double rate) {
    if (rate < 0.25) return 0;
    return rate >= 0.75 ? 0.50 : 0.55;
}

bool apply_shove_read(const Table& T, int me, double strength0, double rate, std::vector<float>& p) {
    const double c = shove_call_threshold(rate);
    const int a = T.aggressor;
    if (c <= 0 || T.street() != 0 || a < 0 || a == me || !T.allin[a] || T.bet <= T.contrib[me]) return false;
    std::fill(p.begin(), p.end(), 0.0f);
    p[strength0 >= c ? 1 : 0] = 1.0f;  // call (all the chips it takes) or fold
    return true;
}

double postflop_aggression(int64_t aggressive, int64_t passive) {
    const int64_t n = aggressive + passive;
    if (n < kAggMinActs) return -1;
    return (double(aggressive) + kAggPrior * kAggPriorActs) / (double(n) + kAggPriorActs);
}

double open_bet_rate(int64_t bets, int64_t chances) {
    if (chances < kOpenMinChances) return -1;
    return (double(bets) + kOpenPrior * kOpenPriorChances) / (double(chances) + kOpenPriorChances);
}

bool apply_bluffer_read(const Table& T, int me, double strength, const std::vector<char>& bluffer, std::vector<float>& p) {
    const int a = T.aggressor;
    if (T.street() == 0 || a < 0 || a == me || a >= int(bluffer.size()) || !bluffer[a] || T.bet <= T.contrib[me]) return false;
    if (strength < kBluffCall || p.size() < 2 || p[0] <= 0) return false;
    p[1] += p[0], p[0] = 0.0f;
    return true;
}

bool apply_station_read(const Table& T, int me, double strength, const std::vector<char>& station, std::vector<float>& p) {
    if (T.street() == 0) return false;
    bool on = false;
    for (int j = 0; j < int(station.size()) && j < int(T.folded.size()); ++j)
        on |= j != me && station[j] && T.seated[j] && !T.folded[j] && !T.allin[j];
    if (!on) return false;
    const int A = int(p.size());
    if (strength >= kStationValue) {
        const auto L = T.legal();
        int big = -1;
        for (int a = A - 2; a >= 2 && big < 0; --a)
            if (L[a]) big = a;
        if (big < 0 && L[A - 1]) big = A - 1;
        if (big < 0) return false;  // nothing to bet or raise
        std::fill(p.begin(), p.end(), 0.0f);
        p[big] = 1.0f;
        return true;
    }
    if (strength >= kStationBluff) return false;
    double kept = 0;
    for (int a = 0; a < 2; ++a) kept += p[a];
    for (int a = 2; a < A; ++a) p[a] = 0.0f;
    if (kept > 0)
        for (int a = 0; a < 2; ++a) p[a] = float(p[a] / kept);
    else
        p[1] = 1.0f;  // every move was a bet or raise: check or call
    return true;
}

namespace {

int index_of(const char* const* names, int n, const std::string& x, const char* what) {
    for (int k = 0; k < n; ++k)
        if (x == names[k]) return k;
    throw std::runtime_error(std::string("net.json mined_rules: unknown ") + what + " " + x);
}

}  // namespace

std::vector<MinedRule> parse_mined_rules(const std::string& json_text) {
    const auto j = nlohmann::json::parse(json_text);
    std::vector<MinedRule> out;
    for (const auto& r : j) {
        MinedRule m;
        m.id = r.value("id", std::string());
        for (const auto& c : r.at("when")) {
            MinedCond mc;
            mc.feature = index_of(kMinedFeatures, kMinedNFeatures, c.at(0).get<std::string>(), "descriptor");
            const auto op = c.at(1).get<std::string>();
            mc.op = op == "<=" ? 0 : op == ">" ? 1 : op == "==" ? 2 : -1;
            if (mc.op < 0) throw std::runtime_error("net.json mined_rules: unknown operator " + op);
            mc.value = c.at(2).get<float>();
            m.when.push_back(mc);
        }
        m.move = index_of(kMinedMoves, kMinedNMoves, r.at("do").get<std::string>(), "move");
        const auto mode = r.at("mode").get<std::string>();
        m.mode = mode == "only" ? 0 : mode == "never" ? 1 : mode == "mix" ? 2 : -1;
        if (m.mode < 0) throw std::runtime_error("net.json mined_rules: unknown mode " + mode);
        m.w = m.mode == 2 ? r.at("w").get<float>() : 1.0f;
        out.push_back(m);
    }
    return out;
}

std::vector<float> mined_descriptors(const Table& T, int me, int hole0, int hole1, double strength) {
    const int hi = std::max(hole0, hole1) >> 2, lo = std::min(hole0, hole1) >> 2;
    const int64_t to_call = std::max<int64_t>(T.bet - T.contrib[me], 0);
    int64_t pot = T.dead;
    int live = 0, others_in = 0, button = 0;
    bool allin_live = false;
    for (int j = 0; j < int(T.folded.size()); ++j) {
        pot += T.contrib[j];
        if (!T.seated[j]) continue;
        button = j;  // the button sits last
        if (T.folded[j]) continue;
        ++live;
        allin_live |= T.allin[j] != 0;
        others_in += j != me && T.contrib[j] == T.bet;
    }
    const int st = T.street();
    const float potf = float(pot), callf = float(to_call);
    return {float(st),
            float(me == 0 ? 1 : me == 1 ? 2 : 0),
            float(me >= 2 ? button - me : -1),
            float(T.avail[me] + T.contrib[me]) / float(BB),
            callf / float(BB),
            potf / float(BB),
            callf / std::max(potf + callf, 1.0f),
            float(T.avail[me]) / std::max(potf, 1.0f),
            float(T.raises),
            float(T.pre_raises),
            float(live),
            float(others_in),
            float(st == 0 && T.pre_raises == 0 && T.bet == BB && me >= 2),
            float(allin_live && to_call > 0),
            float(T.aggressor == me),
            float(hi),
            float(lo),
            float(hi == lo),
            float((hole0 & 3) == (hole1 & 3)),
            float(hi - lo),
            float(strength)};
}

std::array<int, kMinedNMoves> mined_slots(const Table& T) {
    const auto L = T.legal();
    const int A = int(L.size());
    std::array<int, kMinedNMoves> s{L[0] ? 0 : -1, L[1] ? 1 : -1, -1, -1, L[A - 1] ? A - 1 : -1};
    for (int a = 2; a < A - 1; ++a)
        if (L[a]) {
            if (s[2] < 0) s[2] = a;
            s[3] = a;
        }
    return s;
}

int apply_mined_rules(const Table& T, int me, int hole0, int hole1, double strength, const std::vector<MinedRule>& rules,
                      std::vector<float>& p) {
    if (rules.empty()) return 0;
    const auto x = mined_descriptors(T, me, hole0, hole1, strength);
    const auto sl = mined_slots(T);
    int matched = 0;
    for (const auto& r : rules) {
        bool on = true;
        for (const auto& c : r.when) {
            const float v = x[c.feature];
            on = on && (c.op == 0 ? v <= c.value : c.op == 1 ? v > c.value : v == c.value);
        }
        if (!on) continue;
        ++matched;
        const int s = sl[r.move];
        if (s < 0) continue;
        if (r.mode == 1) {
            never(p, s, -1);
            continue;
        }
        const float w = r.mode == 0 ? 1.0f : r.w;
        for (size_t a = 0; a < p.size(); ++a) p[a] = (1 - w) * p[a] + (int(a) == s ? w : 0.0f);
    }
    return matched;
}

}  // namespace kestrel
