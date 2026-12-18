#include <algorithm>
#include <cmath>
#include <cstdio>
#include <fstream>
#include <numeric>
#include <random>
#include <string>
#include <vector>

#include <nlohmann/json.hpp>

#include "kestrel/codec_acpc.hpp"
#include "kestrel/play_rules.hpp"
#include "kestrel/headsup.hpp"
#include "kestrel/icm.hpp"
#include "kestrel/net.hpp"
#include "kestrel/ninemax_spot.hpp"
#include "kestrel/practice.hpp"
#include "kestrel/buckets.hpp"
#include "kestrel/table.hpp"

using namespace kestrel;
using nlohmann::json;

namespace {

struct Check {
    std::string name;
    double tol, worst = 0;
    bool relative = false;  // the tolerance scales with the value's size above 1 (float32 against double)
    long n = 0, bad = 0;
    std::string first;
    void cmp(double got, double want, const std::string& where) {
        double e = std::fabs(got - want) / (relative ? std::max(1.0, std::fabs(want)) : 1.0);
        worst = std::max(worst, e);
        ++n;
        if (!(e <= tol)) {
            if (!bad) first = where + ": got " + std::to_string(got) + ", want " + std::to_string(want);
            ++bad;
        }
    }
    void eq(long got, long want, const std::string& where) { cmp(double(got), double(want), where); }
};

}

int main(int argc, char** argv) {
    std::string vdir, model, pack, nine, mined_path;
    for (int k = 1; k + 1 < argc; k += 2) {
        std::string a = argv[k];
        (a == "--vectors" ? vdir : a == "--model" ? model : a == "--pack" ? pack : a == "--nine-max" ? nine
                                 : a == "--mined" ? mined_path : vdir) = argv[k + 1];
    }
    if (vdir.empty() || model.empty() || pack.empty()) {
        std::fprintf(stderr, "usage: kestrel_selftest --vectors DIR --model MODEL_DIR --pack PACK_DIR\n");
        return 2;
    }
    std::ifstream vf(nine.empty() ? vdir + "/vectors_nm17.json" : nine);
    json V = json::parse(vf);
    Net net(model);
    const NetInfo& info = net.info();
    // the model's mined rules, or (--mined FILE, a {"rules": [...]} file: research rule_mine.py) a test set in their
    // place, checked against vectors written with the same file (advisor_vectors.py --mined)
    std::vector<MinedRule> mined = info.mined;
    if (!mined_path.empty()) {
        std::ifstream mf(mined_path);
        mined = parse_mined_rules(json::parse(mf).at("rules").dump());
    }
    Menu menu = Menu::named(info.menu);

    Check actor{"actor", 0}, street{"street", 0}, legal{"legal", 0}, targets{"targets", 0}, feat{"features", 2e-5, 0, true},
        str{"strength", 1e-5}, logit{"logits", 2e-3}, value{"value", 2e-3}, pay{"payoffs", 1e-2},
        eq0{"start ICM", 1e-5}, done{"hand over", 0}, icmc{"ICM cases", 1e-5},
        rules{"play rules (pro)", 5e-3};
    int h = 0;
    for (auto& H : V["hands"]) {
        std::string w0 = "hand " + std::to_string(h++);
        std::vector<int64_t> stacks = H["stacks"].get<std::vector<int64_t>>();
        Table T(stacks, menu, info.rules);
        if (H.contains("cards")) {  // the deal: the hole cards, then the board (research board_of)
            auto cd = H["cards"].get<std::vector<int>>();
            const size_t at = 2 * stacks.size();
            if (cd.size() >= at + 5) T.board.assign(cd.begin() + at, cd.begin() + at + 5);
        }
        TourneyCtx ctx;
        if (!H["pay"].is_null()) {
            ctx.pay = H["pay"].get<std::vector<double>>();
            if (H.contains("bounty") && !H["bounty"].is_null()) ctx.bounty = H["bounty"].get<std::vector<double>>();
            ctx.eq0 = start_equity(std::vector<double>(stacks.begin(), stacks.end()), ctx);
            auto want = H["eq0"].get<std::vector<double>>();
            for (size_t j = 0; j < want.size(); ++j) eq0.cmp(ctx.eq0[j], want[j], w0 + " seat " + std::to_string(j));
        }
        auto bks = H["buckets"].get<std::vector<std::vector<int>>>();
        int s = 0;
        for (auto& St : H["steps"]) {
            std::string w = w0 + " step " + std::to_string(s++);
            actor.eq(T.actor(), St["actor"].get<int>(), w);
            street.eq(T.street(), St["street"].get<int>(), w);
            if (T.actor() != St["actor"].get<int>()) break;
            std::vector<float> t;
            auto L = T.legal(&t);
            auto wl = St["legal"].get<std::vector<int>>();
            auto wt = St["targets"].get<std::vector<long>>();
            for (size_t k = 0; k < wl.size(); ++k) legal.eq(L[k], wl[k], w + " slot " + std::to_string(k));
            for (size_t k = 0; k < wt.size(); ++k) targets.eq(long(t[k]), wt[k], w + " size " + std::to_string(k));
            auto f = features(T, info, ctx.pay.empty() ? nullptr : &ctx);
            auto wf = St["feat"].get<std::vector<double>>();
            for (size_t k = 0; k < wf.size(); ++k) feat.cmp(f[k], wf[k], w + " feature " + std::to_string(k));
            int i = T.actor();
            std::array<int, 4> bk{bks[i][0], bks[i][1], bks[i][2], bks[i][3]};
            float sv = strength(info, T.street(), bk[T.street()]);
            str.cmp(sv, St["strength"].get<double>(), w);
            std::vector<float> lg;
            float v;
            std::vector<float> rf(wf.begin(), wf.end());
            net.forward(rf, bk, T.street(), float(St["strength"].get<double>()), lg, v);
            auto wlg = St["logits"].get<std::vector<double>>();
            for (size_t k = 0; k < wlg.size(); ++k) logit.cmp(lg[k], wlg[k], w + " logit " + std::to_string(k));
            value.cmp(v, St["value"].get<double>(), w);
            if (St.contains("rules") && H.contains("cards")) {  // the pro's rule set against research's pro_rules.py
                auto cd = H["cards"].get<std::vector<int>>();
                auto p = net.policy(lg, L);
                apply_play_rules(T, i, cd[2 * i], cd[2 * i + 1], p, info.pro_rules);
                apply_mined_rules(T, i, cd[2 * i], cd[2 * i + 1], St["strength"].get<double>(), mined, p);
                auto want = St["rules"].get<std::vector<double>>();
                for (size_t k = 0; k < want.size(); ++k) rules.cmp(p[k], want[k], w + " slot " + std::to_string(k));
            }
            T.step(St["action"].get<int>());
        }
        done.eq(T.done(), 1, w0);
        done.eq(T.showdown(), H["showdown"].get<bool>(), w0 + " showdown");
        auto u = T.payoffs(H["ranks"].get<std::vector<int>>());
        auto wu = H["payoffs"].get<std::vector<double>>();
        for (size_t j = 0; j < wu.size(); ++j) pay.cmp(u[j], wu[j], w0 + " seat " + std::to_string(j));
    }
    int c = 0;
    for (auto& C : V["icm"]) {
        auto e = icm(C["stacks"].get<std::vector<double>>(), C["pay"].get<std::vector<double>>());
        auto want = C["eq"].get<std::vector<double>>();
        for (size_t j = 0; j < want.size(); ++j) icmc.cmp(e[j], want[j], "case " + std::to_string(c));
        ++c;
    }
    // Malmuth-Weitzman against enumeration of every bust order (the Python check, icm_pushfold.py --selftest)
    Check mwc{"ICM Malmuth-Weitzman", 1e-9};
    {
        std::mt19937 g(5);
        std::uniform_real_distribution<double> u(1, 100);
        for (int P : {3, 4, 5, 6}) {
            std::vector<double> st(P), pay(P - 1);
            for (auto& x : st) x = u(g);
            for (auto& x : pay) x = u(g);
            std::sort(pay.rbegin(), pay.rend());
            std::vector<int> order(P);
            std::iota(order.begin(), order.end(), 0);
            std::vector<double> ref(P, 0.0);
            do {  // order[0] busts first and takes place P
                double pr = 1;
                std::vector<int> left(order.begin(), order.end());
                for (int j : order) {
                    double sum = 0;
                    for (int i : left) sum += 1 / st[i];
                    pr *= (1 / st[j]) / sum;
                    left.erase(std::find(left.begin(), left.end(), j));
                }
                for (int k = 0; k < P; ++k) ref[order[k]] += pr * (P - 1 - k < int(pay.size()) ? pay[P - 1 - k] : 0.0);
            } while (std::next_permutation(order.begin(), order.end()));
            auto got = icm_mw(st, pay);
            for (int j = 0; j < P; ++j) mwc.cmp(got[j], ref[j], "MW " + std::to_string(P) + " players, seat " + std::to_string(j));
        }
    }
    Check hturn{"hu: our turn", 0}, hnode{"hu: node", 0}, hbk{"hu: bucket", 0}, hn{"hu: options", 0},
        hkind{"hu: kinds", 0}, hprob{"hu: probs", 1e-5}, hto{"hu: raise to", 50}, fagree{"hu floor: agree", 0.005};
    acpc::Game g;
    int hc = 0, fc = 0, floored = 0;
    // one heads-up file through the codec and an engine; strict: every check counts, else only whole-case agreement
    auto run_hu = [&](const std::string& file, HUBlueprint& bp, bool strict, int& n) {
        std::ifstream hf(file);
        if (!hf) return;
        json HV = json::parse(hf);
        long cases = 0, bad = 0;
        for (auto& C : HV["cases"]) {
            std::string w = "case " + std::to_string(n++) + " '" + C["action"].get<std::string>() + "'";
            HUSpot sp;
            bool mine = acpc::spot(C["action"], C["pos"], C["hole"].get<std::vector<std::string>>(),
                                   C["board"].get<std::vector<std::string>>(), g, sp);
            if (strict) hturn.eq(mine, 1, w);
            if (!mine) continue;
            if (strict) {
                hto.eq(sp.min_to, C["legal"]["min_to"].get<long>(), w + " min_to");
                hto.eq(sp.max_to, C["legal"]["max_to"].get<long>(), w + " max_to");
            }
            auto ans = bp.decide(sp, true, 50);
            floored += !strict && ans.floored;
            if (C["node"].is_null()) {
                if (strict) hnode.eq(ans.on_tree, 0, w);
                continue;
            }
            auto& d = C["dist"];
            bool same = ans.node == C["node"].get<long>() && ans.options.size() == d.size();
            for (size_t k = 0; same && k < d.size(); ++k)
                same = std::fabs(ans.options[k].prob - d[k][2].get<double>()) <= 1e-5;
            ++cases, bad += !same;
            if (!strict) continue;
            hnode.eq(ans.node, C["node"].get<long>(), w);
            hbk.eq(ans.bucket, C["bucket"].get<long>(), w);
            hn.eq(long(ans.options.size()), long(d.size()), w);
            for (size_t k = 0; k < std::min(ans.options.size(), d.size()); ++k) {
                const auto& o = ans.options[k];
                std::string kind = d[k][0];
                char want = kind == "fold" ? 'f' : kind == "call" ? 'k' : 'b';
                hkind.eq(o.kind, want, w + " option " + std::to_string(k));
                hprob.cmp(o.prob, d[k][2].get<double>(), w + " option " + std::to_string(k));
                if (o.kind == 'b' && !d[k][1].is_null())
                    hto.eq(o.to, d[k][1].get<long>(), w + " option " + std::to_string(k));
            }
        }
        // the floor ranks tied hands by deck order where Python's sort is arbitrary, so a few cases may differ
        if (!strict && cases) fagree.cmp(double(bad) / double(cases), 0.0, "share of cases that differ");
    };
    HUBlueprint plain(pack, 0.05, 0.0);
    run_hu(vdir + "/vectors_headsup.json", plain, true, hc);
    HUBlueprint with_floor(pack, 0.05, 0.9);
    run_hu(vdir + "/vectors_headsup_floor.json", with_floor, false, fc);

    // the platform adapter: self-played hands at 2-9 players, re-described as a platform would (its own seat order,
    // button, chips at 40 a big blind, the prizes left) must give the network's own decision at every step
    buckets_init(pack);
    Check rturn{"9max replay: ok", 0}, rprob{"9max replay: probs", 1e-5}, rto{"9max replay: to", 1e-6};
    std::mt19937_64 rng(7);
    int rdec = 0;
    // the batched forward pass must equal the single one, and search must give one legal move with values
    Check bfwd{"9max batch: logits", 1e-4}, bval{"9max batch: value", 1e-4}, srch{"9max search: ok", 0};
    std::vector<float> BF, BS, BL, BLg;
    std::vector<int> BK, BSt;
    std::vector<float> BV;
    int searched = 0, fallen = 0;
    const double cb = 40;  // platform chips per big blind
    for (int hand = 0; hand < 300; ++hand) {
        const int n = 2 + hand % 8;
        std::vector<int> who(9, -1);  // Kestrel seat -> platform seat; the platform's button is seat b
        const int b = int(rng() % n);
        if (n == 2) {
            who[0] = b, who[1] = (b + 1) % n;
        } else {
            who[0] = (b + 1) % n, who[1] = (b + 2) % n;
            for (int k = 0; k < n - 2; ++k) who[9 - (n - 2) + k] = (b + 3 + k) % n;
        }
        std::vector<int64_t> stacks(9, 0);
        NMSpot sp;
        sp.players.resize(n);
        for (int s = 0; s < 9; ++s)
            if (who[s] >= 0) {
                stacks[s] = BB * (2 + int64_t(rng() % 60));
                sp.players[who[s]] = {"p" + std::to_string(who[s]), double(stacks[s]) / BB * cb};
            }
        sp.button = "p" + std::to_string(b), sp.sb = cb / 2, sp.bb = cb, sp.ante = info.rules.ante_bb * cb;
        static const double prizes[9] = {0.30, 0.20, 0.145, 0.105, 0.08, 0.065, 0.05, 0.035, 0.02};
        TourneyCtx ctx;
        ctx.pay.assign(9, 0.0);
        for (int k = 0; k < n; ++k) ctx.pay[k] = prizes[k], sp.payouts.push_back(prizes[k]);
        ctx.eq0 = icm(std::vector<double>(stacks.begin(), stacks.end()), ctx.pay);
        std::vector<int> deck(52);
        std::iota(deck.begin(), deck.end(), 0);
        std::shuffle(deck.begin(), deck.end(), rng);
        std::vector<std::array<int, 4>> bk(9);
        std::vector<std::array<int, 2>> hole(9);
        int d = 10 * 2;
        for (int s = 0; s < 9; ++s) {
            if (who[s] < 0) continue;
            hole[s] = {deck[2 * s], deck[2 * s + 1]};
            int c[7] = {hole[s][0], hole[s][1], deck[d], deck[d + 1], deck[d + 2], deck[d + 3], deck[d + 4]};
            bk[s] = {bucket_of(c, 2), bucket_of(c, 5), bucket_of(c, 6), bucket_of(c, 7)};
        }
        Rules adapter = info.rules;  // ninemax_decide applies the early-shove rule to its own moves; so does this reference
        adapter.early_shove_bb = 15.0;
        Table T(stacks, menu, adapter);
        T.board.assign(deck.begin() + d, deck.begin() + d + 5);  // the reference sees the board, as the platform does
        const int nb[4] = {0, 3, 4, 5};
        std::vector<int64_t> base(9, 0);
        int cur = 0;
        while (!T.done()) {
            const int i = T.actor(), st = T.street();
            if (st != cur) base = T.contrib, cur = st;
            std::vector<float> t;
            auto L = T.legal(&t);
            auto f = features(T, info, &ctx);
            std::vector<float> lg;
            float v;
            net.forward(f, bk[i], st, strength(info, st, bk[i][st]), lg, v);
            auto p = net.policy(lg, L);
            BF.insert(BF.end(), f.begin(), f.end()), BK.insert(BK.end(), bk[i].begin(), bk[i].end());
            BSt.push_back(st), BS.push_back(strength(info, st, bk[i][st])), BLg.insert(BLg.end(), lg.begin(), lg.end());
            BV.push_back(v);
            sp.me = "p" + std::to_string(who[i]);
            sp.hole = {card_str(hole[i][0]), card_str(hole[i][1])};
            sp.board.clear();
            for (int k = 0; k < nb[st]; ++k) sp.board.push_back(card_str(deck[d + k]));
            std::string w = "hand " + std::to_string(hand) + " decision " + std::to_string(rdec++);
            if (info.feat_tourney) {  // as ninemax_decide does (with the model's own mined rules, as it reads them)
                apply_play_rules(T, i, hole[i][0], hole[i][1], p, info.pro_rules);
                apply_mined_rules(T, i, hole[i][0], hole[i][1], strength(info, st, bk[i][st]), info.mined, p);
            }
            auto adv = ninemax_decide(net, sp);
            rturn.eq(adv.error.empty() && adv.translated == 0, 1, w + " " + adv.error);
            std::vector<double> got(menu.A, 0.0);
            for (auto& o : adv.options) {
                got[o.slot] = o.prob;
                if (o.slot >= 2)
                    rto.cmp(o.to, double((o.slot == menu.A - 1 ? T.avail[i] : int64_t(t[o.slot - 2])) - base[i]) / BB * cb, w);
            }
            for (int a = 0; a < menu.A; ++a) rprob.cmp(got[a], L[a] ? p[a] : 0.0, w + " slot " + std::to_string(a));
            if (rdec % 40 == 0) {
                SearchConfig sc;
                sc.samples = 64, sc.robust = (rdec / 40) % 2;
                auto sa = ninemax_decide(net, sp, &sc);
                int ones = 0;
                bool fine = sa.error.empty();
                for (auto& o : sa.options) {
                    ones += o.prob == 1.0, fine = fine && (!sa.searched || std::isfinite(o.q));
                    if (sa.ess_fallback) fine = fine && std::fabs(o.prob - (L[o.slot] ? p[o.slot] : 0.0)) < 1e-5;
                }
                // search plays one move, unless it fell back or a mined rule rewrote it after (a mix rule leaves two)
                fine = fine && (!sa.searched || ((ones == 1 || sa.ess_fallback || sa.mined_rules > 0) && sa.ess >= 1 &&
                                                 sa.ess <= 64.0001));
                fine = fine && (!sa.searched || sa.ess_fallback == (sa.ess < sc.min_ess * 64));
                fallen += sa.ess_fallback;
                srch.eq(fine, 1, w + " " + sa.error);
                searched += sa.searched;
            }
            const int act = std::discrete_distribution<int>(p.begin(), p.end())(rng);
            const int64_t to_call = T.bet - T.contrib[i];
            NMAction na{sp.me, st, "", 0};
            if (act == 0) na.kind = "fold";
            else if (act == 1) na.kind = to_call ? "call" : "check";
            else if (act == menu.A - 1) na.kind = "allin", na.to = double(T.avail[i] - base[i]) / BB * cb;
            else na.kind = "raise", na.to = double(int64_t(t[act - 2]) - base[i]) / BB * cb;
            sp.actions.push_back(na);
            T.step(act);
        }
    }

    {
        const int B = int(BV.size()), A = menu.A;
        std::vector<float> lg(size_t(B) * A), v(B);
        net.forward_batch(B, BF.data(), BK.data(), BSt.data(), BS.data(), lg.data(), v.data());
        for (int i = 0; i < B; ++i) {
            for (int a = 0; a < A; ++a) bfwd.cmp(lg[size_t(i) * A + a], BLg[size_t(i) * A + a], "row " + std::to_string(i));
            bval.cmp(v[i], BV[i], "row " + std::to_string(i));
        }
        srch.eq(searched > 5, 1, "searched decisions: " + std::to_string(searched));
        std::printf("9max search: %d searched, %d below the ESS floor (the network's policy)\n", searched, fallen);
    }
    // a PKO model: whole practice tournaments with bounties, settled by the knockout rule (the winner(s) of the pot
    // that took a player's last chips, split on ties); every bust's bounty must land somewhere, so the places' prizes
    // and the bounty cash collected add up to the prize pool exactly
    Check pko{"practice PKO: money", 1e-9};
    if (info.feat_bounty > 0)
        for (uint64_t seed : {1, 2, 3}) {
            PracticeConfig pc;
            pc.seed = seed, pc.bounty = 0.5;
            PracticeTournament pt(net, pc, "selftest");
            while (!pt.over() && pt.hands() < 2000) pt.play_hand([](const json&) {});
            double total = 0;
            for (auto& r : pt.standings()) total += r["prize"].get<double>();
            pko.cmp(pt.over() ? total : -1, 1.0, "tournament " + std::to_string(seed) + ", " +
                                                      std::to_string(pt.hands()) + " hands");
        }
    // a lineup of models (one network under three names) and a user seat: every seat keeps its model, the user's seat
    // is asked for each of its moves and only for them, and the prizes add up to the pool
    Check lineup{"practice lineup", 1e-9};
    if (info.feat_tourney && info.feat_bounty == 0)
        for (uint64_t seed : {1, 2}) {
            PracticeConfig pc;
            pc.seed = seed, pc.players = 7;
            std::vector<PracticeSeat> l{{"a", &net}, {"b", &net}, {"you", nullptr}, {"c", &net}};
            PracticeTournament pt(l, pc);
            int asked = 0, wrong = 0;
            while (!pt.over() && pt.hands() < 2000)
                pt.play_hand([](const json&) {}, [&](const json& q) {
                    ++asked;
                    bool mine = false;
                    for (auto& st : q["seats"])
                        if (st["seat"] == q["actor"]) mine = st["you"].get<bool>();
                    wrong += !mine;
                    return q["choices"][0]["slot"].get<int>();  // the user always takes the first choice (fold or check)
                });
            double total = 0;
            int bad_model = 0, k = 0;
            const char* want[7] = {"a", "b", "You", "c", "a", "b", "a"};  // cycled past the user: the first model
            for (auto& r : pt.standings()) total += r["prize"].get<double>(), bad_model += r["model"] != want[k++];
            double pool = 0;  // seven players: the top seven prizes
            for (int j = 0; j < pc.players; ++j) pool += pc.payouts[j];
            lineup.cmp(pt.over() ? total : -1, pool, "tournament " + std::to_string(seed));
            lineup.eq(asked > 0 && wrong == 0, 1, "the user was asked " + std::to_string(asked) + " times, " +
                                                     std::to_string(wrong) + " not for their own seat");
            lineup.eq(bad_model, 0, "seats with the wrong model");
        }
    // odd chips (2026-12-02): a big blind of 340 platform chips is 0.29 of Kestrel's; a player with 341 who called 340 has
    // a chip left and acts again on the flop (stacks rounded down read them all in: "it is not net20's turn"), and a
    // raise to 341 not marked all-in is still all in
    Check odd{"odd chips", 0};
    {
        auto spot = [](const std::string& me, const json& acts, const json& board) {
            json players = json::array();
            for (auto& [id, st] : std::vector<std::pair<std::string, int>>{
                     {"net20", 341}, {"net23", 3785}, {"net32", 746}, {"kestrel", 2759}, {"net4", 5566}, {"net13", 7796}, {"net30", 6007}})
                players.push_back({{"id", id}, {"stack", st}});
            return NMSpot::from_json({{"game", "ninemax"}, {"players", players}, {"button", "net30"}, {"me", me}, {"sb", 170},
                                      {"bb", 340}, {"ante", 340}, {"hole", {"8s", "Ks"}}, {"board", board}, {"actions", acts},
                                      {"payouts", {0.4, 0.3, 0.2, 0.1}}});
        };
        json folds = json::array();
        for (auto p : {"net32", "kestrel", "net4", "net13", "net30"})
            folds.push_back({{"player", p}, {"street", 0}, {"kind", "fold"}, {"to", 0}});
        json called = folds;
        called.push_back({{"player", "net20"}, {"street", 0}, {"kind", "call"}, {"to", 340}});
        called.push_back({{"player", "net23"}, {"street", 0}, {"kind", "check"}, {"to", 340}});
        auto a1 = ninemax_decide(net, spot("net20", called, {"Jc", "Qc", "Jd"}));
        odd.eq(a1.error.empty() && !a1.options.empty(), 1, "a chip left after calling: " + a1.error);
        json shoved = folds;
        shoved.push_back({{"player", "net20"}, {"street", 0}, {"kind", "raise"}, {"to", 341}});
        auto a2 = ninemax_decide(net, spot("net23", shoved, json::array()));
        bool raises = false;
        for (auto& o : a2.options) raises |= o.action == "raise" || o.action == "allin";
        odd.eq(a2.error.empty() && !a2.options.empty() && !raises, 1, "a raise to the whole stack is all in: " + a2.error);
    }
    bool ok = true;
    std::printf("kestrel self-test: %zu 9-max hands, %d ICM cases, %d heads-up decisions, %d with the defence floor "
                "(%d floored), %d replayed platform decisions\n", V["hands"].size(), c, hc, fc, floored, rdec);
    for (Check* k : {&actor, &street, &legal, &targets, &feat, &str, &logit, &value, &done, &pay, &eq0, &icmc, &rules, &hturn,
                     &hnode, &hbk, &hn, &hkind, &hprob, &hto, &fagree, &rturn, &rprob, &rto, &mwc, &bfwd, &bval, &srch, &pko, &lineup, &odd}) {
        std::printf("  %-6s %-10s %6ld checks, worst error %.2e (tolerance %.0e)%s\n", k->bad ? "FAIL" : "ok",
                    k->name.c_str(), k->n, k->worst, k->tol, k->bad ? "" : "");
        if (k->bad) {
            std::printf("         %ld bad; first: %s\n", k->bad, k->first.c_str());
            ok = false;
        }
    }
    std::printf(ok ? "PASS\n" : "FAIL\n");
    return ok ? 0 : 1;
}
