// Kestrel's play rules (play_rules.hpp) on spots built by hand: purify, the three-way fold, the shove read and the
// station read, the bluffer read; the pro's set; mined rules.
//   kestrel_play_rules_check
#include <cmath>
#include <cstdio>
#include <string>
#include <vector>

#include "kestrel/play_rules.hpp"

using namespace kestrel;

static bool ok = true;
static void check(bool c, const std::string& what) {
    std::printf("  %s %s\n", c ? "ok  " : "FAIL", what.c_str());
    ok &= c;
}

int main() {
    const Menu menu = Menu::named("mtt");
    Rules rules;
    rules.ante_bb = 1.0, rules.open_limp = false;
    const std::vector<int64_t> stacks(9, 20 * BB);
    const int A = menu.A;
    auto card = [](int rank, int suit) { return rank * 4 + suit; };

    {  // purify: a 2% move is dropped and the rest renormalised
        Table T(stacks, menu, rules);
        std::vector<float> p(A, 0.0f);
        p[0] = 0.02f, p[2] = 0.98f;
        apply_play_rules(T, T.actor(), card(12, 0), card(10, 1), p);
        check(p[0] == 0.0f && std::fabs(p[2] - 1.0f) < 1e-6, "purify drops a 2% fold of AQo");
    }
    {  // the three-way fold: UTG raises, UTG+1 calls, MP holds KTo (not premium) and must fold; JJ is kept
        Table T(stacks, menu, rules);
        T.step(2), T.step(1);
        std::vector<float> p(A, 0.0f), q;
        p[1] = 0.6f, p[2] = 0.4f;
        q = p;
        apply_play_rules(T, T.actor(), card(11, 0), card(8, 1), p);
        check(p[0] == 1.0f, "three-way pot: KTo folds");
        apply_play_rules(T, T.actor(), card(9, 0), card(9, 1), q);
        check(q[0] == 0.0f && std::fabs(q[1] - 0.6f) < 1e-6, "three-way pot: JJ keeps its move");
    }
    {  // the shove read: UTG moves all in, everyone folds to the big blind
        check(shove_rate(5, 10) < 0, "fewer than 15 hands: no read");
        const double pro = shove_rate(21, 33), bot = shove_rate(30, 171);
        std::printf("       21 shoves in 33 hands reads %.3f; 30 in 171 reads %.3f\n", pro, bot);
        check(shove_call_threshold(pro) == 0.55 && shove_call_threshold(bot) == 0.0, "the pro's test is read, a busy bot is not");
        // the prior holds the read back: 90 in 100 reads 0.71 (call from 0.55, which takes 232 bb/100 of the 247)
        check(shove_call_threshold(shove_rate(90, 100)) == 0.55, "90 shoves in 100 hands: call from 0.55");
        check(shove_call_threshold(shove_rate(190, 200)) == 0.50, "190 in 200: call from 0.50");
        Table T(stacks, menu, rules);
        T.step(A - 1);
        while (T.actor() != 1) T.step(0);
        std::vector<float> p(A, 0.0f), q, r;
        p[0] = 0.9f, p[1] = 0.1f;
        q = p, r = p;
        check(apply_shove_read(T, 1, 0.58, 0.40, p) && p[1] == 1.0f, "strength 0.58 against a 40% shover: call");
        check(apply_shove_read(T, 1, 0.50, 0.40, q) && q[0] == 1.0f, "strength 0.50 against a 40% shover: fold");
        check(!apply_shove_read(T, 1, 0.80, 0.10, r) && r[0] == 0.9f, "a 10% shover: the network's own move");
    }
    {  // the station read: UTG raises, the big blind calls; on the flop the big blind acts first, UTG a station
        check(postflop_aggression(0, 20) < 0, "fewer than 30 postflop bets and calls: no read");
        check(is_station(postflop_aggression(0, 40)) && !is_station(postflop_aggression(55, 45)),
              "40 calls and no bets reads a station; 55 bets in 100 does not");
        Table T(stacks, menu, rules);
        const int utg = T.actor();
        T.step(2);
        while (T.street() == 0) T.step(T.actor() == 1 ? 1 : 0);
        check(T.actor() == 1, "the big blind acts first on the flop");
        std::vector<char> station(9, 0), none(9, 0);
        station[utg] = 1;
        std::vector<float> p(A, 0.0f), q, r, z;
        p[1] = 0.7f, p[2] = 0.3f;
        q = p, r = p, z = p;
        const auto L = T.legal();
        int big = -1;
        for (int a = A - 2; a >= 2 && big < 0; --a)
            if (L[a]) big = a;
        check(apply_station_read(T, 1, 0.70, station, p) && big >= 2 && p[big] == 1.0f, "strength 0.70: the biggest bet");
        check(apply_station_read(T, 1, 0.30, station, q) && q[1] == 1.0f && q[2] == 0.0f, "strength 0.30: no bluff");
        check(!apply_station_read(T, 1, 0.55, station, r) && r[2] == 0.3f, "strength 0.55: the network's own move");
        check(!apply_station_read(T, 1, 0.70, none, z) && z[2] == 0.3f, "no station in the hand: no change");
    }
    {  // the bluffer read: UTG raises, the big blind calls; on the flop the big blind checks and UTG bets
        check(open_bet_rate(10, 20) < 0, "fewer than 30 chances to bet first: no read");
        check(is_bluffer(open_bet_rate(60, 100)) && !is_bluffer(open_bet_rate(35, 100)),
              "60 first bets in 100 reads a bluffer; 35 does not");
        check(!is_bluffer(open_bet_rate(16, 30)) && is_bluffer(open_bet_rate(17, 30)),
              "after 30 chances: 16 first bets (shrunk to 0.468) is not enough, 17 (0.488) is");
        Table T(stacks, menu, rules);
        const int utg = T.actor();
        T.step(2);
        while (T.street() == 0) T.step(T.actor() == 1 ? 1 : 0);
        T.step(1);  // the big blind checks
        check(T.actor() == utg, "UTG acts after the check");
        T.step(2);  // and bets
        while (T.actor() != 1) T.step(0);
        std::vector<char> bluffer(9, 0), none(9, 0);
        bluffer[utg] = 1;
        std::vector<float> p(A, 0.0f), q, r;
        p[0] = 0.6f, p[1] = 0.4f;
        q = p, r = p;
        check(apply_bluffer_read(T, 1, 0.55, bluffer, p) && p[0] == 0.0f && p[1] == 1.0f, "strength 0.55: call, not fold");
        check(!apply_bluffer_read(T, 1, 0.40, bluffer, q) && q[0] == 0.6f, "strength 0.40: the network's own move");
        check(!apply_bluffer_read(T, 1, 0.55, none, r) && r[0] == 0.6f, "not a bluffer's bet: no change");
    }
    {  // the pro's set (net.json "play_rules": "pro")
        auto fold_to = [&](Table& T, int seat) {
            while (T.actor() != seat) T.step(0);
        };
        {  // bb_defend: UTG raises to 2bb, everyone folds; the big blind's fold goes to the call
            Table T(stacks, menu, rules);
            T.step_to(2 * BB);
            fold_to(T, 1);
            std::vector<float> p(A, 0.0f);
            p[0] = 0.7f, p[1] = 0.3f;
            apply_play_rules(T, 1, card(5, 0), card(0, 1), p, true);
            check(p[0] == 0.0f && p[1] == 1.0f, "pro: the big blind defends 72o against a 2bb raise");
        }
        {  // mp_open: UTG first in with AQo never folds; 72o may
            Table T(stacks, menu, rules);
            std::vector<float> p(A, 0.0f), q;
            p[0] = 0.6f, p[2] = 0.4f;
            q = p;
            apply_play_rules(T, T.actor(), card(12, 0), card(10, 1), p, true);
            check(p[0] == 0.0f && p[2] == 1.0f, "pro: UTG opens AQo");
            apply_play_rules(T, T.actor(), card(5, 0), card(0, 1), q, true);
            check(q[0] == 0.6f, "pro: UTG's 72o keeps its fold");
        }
        {  // btn_steal: folded to the button, any two cards raise to the size nearest 2bb
            Table T(stacks, menu, rules);
            fold_to(T, 8);
            std::vector<float> t;
            const auto L = T.legal(&t);
            int want = -1;
            for (int k = 0; k < menu.S; ++k)
                if (L[2 + k] && (want < 0 || std::fabs(t[k] - 2.0f * BB) < std::fabs(t[want] - 2.0f * BB))) want = k;
            std::vector<float> p(A, 0.0f);
            p[0] = 1.0f;
            apply_play_rules(T, 8, card(5, 0), card(0, 1), p, true);
            check(want >= 0 && p[2 + want] == 1.0f, "pro: the button raises 72o to the size nearest 2bb");
            std::vector<float> q(A, 0.0f);
            q[0] = 1.0f;
            apply_play_rules(T, 8, card(5, 0), card(0, 1), q);
            check(q[0] == 1.0f, "standard: the button's fold stands");
        }
        {  // set_mine: UTG raises to 2.5bb; MP calls 66 with 20bb
            Table T(stacks, menu, rules);
            T.step_to(5 * BB / 2);
            std::vector<float> p(A, 0.0f);
            p[0] = 0.5f, p[A - 1] = 0.5f;
            apply_play_rules(T, T.actor(), card(4, 0), card(4, 1), p, true);
            check(p[1] == 1.0f, "pro: 66 calls a 2.5bb raise");
        }
        {  // bb_no_shove: UTG raises to 3bb, folded to the big blind: its all-in goes to the call
            Table T(stacks, menu, rules);
            T.step_to(3 * BB);
            fold_to(T, 1);
            std::vector<float> p(A, 0.0f);
            p[0] = 0.5f, p[A - 1] = 0.5f;
            apply_play_rules(T, 1, card(12, 0), card(12, 1), p, true);
            check(p[0] == 0.5f && p[1] == 0.5f && p[A - 1] == 0.0f, "pro: the big blind calls AA instead of shoving");
        }
        {  // fold_3way_pro: UTG raises, UTG+1 calls; JJ folds in the pro's set, QQ does not
            Table T(stacks, menu, rules);
            T.step(2), T.step(1);
            std::vector<float> p(A, 0.0f), q;
            p[1] = 0.6f, p[2] = 0.4f;
            q = p;
            apply_play_rules(T, T.actor(), card(9, 0), card(9, 1), p, true);
            check(p[0] == 1.0f, "pro: three-way pot, JJ folds");
            apply_play_rules(T, T.actor(), card(10, 0), card(10, 1), q, true);
            check(q[0] == 0.0f && std::fabs(q[1] - 0.6f) < 1e-6, "pro: three-way pot, QQ keeps its move");
        }
    }
    {  // mined rules (research mined_rules.py): descriptors, parsing, only / never / mix
        Table T(stacks, menu, rules);
        T.step(2);  // UTG raises; UTG+1 to act with 72o
        const int me = T.actor();
        const auto x = mined_descriptors(T, me, card(5, 0), card(0, 1), 0.30);
        check(x[0] == 0 && x[1] == 0 && x[9] == 1 && x[15] == 5 && x[16] == 0 && x[17] == 0 && x[18] == 0 && x[19] == 5,
              "descriptors: preflop, not a blind, one raise, 72o");
        check(x[4] > 0 && x[10] == 9 && x[11] == 1 && x[12] == 0 && std::fabs(x[20] - 0.30f) < 1e-6,
              "descriptors: a raise to call, nine live, one other in, not first in, strength 0.30");
        const auto sl = mined_slots(T);
        check(sl[0] == 0 && sl[1] == 1 && sl[2] >= 2 && sl[3] >= sl[2] && sl[4] == A - 1, "slots: fold, call, raises, all in");
        const auto R = parse_mined_rules(R"([
            {"id": "a", "when": [["street", "==", 0], ["strength", "<=", 0.45], ["to_call_bb", ">", 1.0]], "do": "call", "mode": "never"},
            {"id": "b", "when": [["street", ">", 0.5]], "do": "fold", "mode": "only"},
            {"id": "c", "when": [["pre_raises", "==", 1]], "do": "allin", "mode": "mix", "w": 0.5}])");
        check(R.size() == 3 && R[0].mode == 1 && R[1].move == 0 && R[2].mode == 2 && R[2].w == 0.5f, "parse three rules");
        std::vector<float> p(A, 0.0f);
        p[0] = 0.5f, p[1] = 0.25f, p[2] = 0.25f;
        const int n = apply_mined_rules(T, me, card(5, 0), card(0, 1), 0.30, R, p);
        // a: the call's 0.25 spread over fold and the raise in proportion (2/3, 1/3); c: half of everything to all in
        check(n == 2 && std::fabs(p[0] - 1.0f / 3) < 1e-6 && p[1] == 0.0f && std::fabs(p[2] - 1.0f / 6) < 1e-6 &&
                  std::fabs(p[A - 1] - 0.5f) < 1e-6,
              "never call, then mix half to all in; the postflop rule does not match");
        bool threw = false;
        try {
            parse_mined_rules(R"([{"when": [["moon", "<=", 1]], "do": "call", "mode": "only"}])");
        } catch (const std::exception&) {
            threw = true;
        }
        check(threw, "an unknown descriptor is refused");
    }
    std::printf("%s\n", ok ? "PASS" : "FAIL");
    return ok ? 0 : 1;
}
