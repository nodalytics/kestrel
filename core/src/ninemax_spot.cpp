#include "kestrel/ninemax_spot.hpp"

#include <algorithm>
#include <cmath>
#include <mutex>
#include <numeric>

#include "kestrel/buckets.hpp"
#include "kestrel/headsup.hpp"
#include "kestrel/icm.hpp"
#include "kestrel/play_rules.hpp"
#include "kestrel/practice.hpp"

namespace kestrel {

using json = nlohmann::json;

namespace {

double bounties_of(const NMSpot& sp) {
    double b = 0;
    for (auto& p : sp.players) b += std::max(p.bounty, 0.0);
    return b;
}

// the other players in the field (a multi-table tournament), or none: the table is the field
std::vector<double> field_others(const NMSpot& sp) {
    const int n = int(sp.players.size());
    std::vector<double> others;
    if (!sp.field_stacks.empty()) {  // every stack left, this table's included: take out the nearest to each of ours
        others = sp.field_stacks;
        for (auto& p : sp.players) {
            if (others.empty()) break;
            auto it = std::min_element(others.begin(), others.end(),
                                       [&](double a, double b) { return std::fabs(a - p.stack) < std::fabs(b - p.stack); });
            others.erase(it);
        }
        return others;
    }
    if (sp.players_left <= n) return others;
    const int m = sp.players_left - n;
    double table = 0;
    for (auto& p : sp.players) table += p.stack;
    double each = table / n;  // no average given: the others at this table's average
    if (sp.average_stack > 0) each = std::max(1e-9, (sp.average_stack * sp.players_left - table) / m);
    others.assign(m, each);
    return others;
}

// field_icm is a few tens of milliseconds; a hand's decisions share their starting stacks, so keep the last few
FieldIcm cached_field_icm(const std::vector<double>& table, const std::vector<double>& others, const std::vector<double>& ladder) {
    struct Entry {
        std::vector<double> table, others, ladder;
        FieldIcm f;
    };
    static std::mutex mu;
    static std::vector<Entry> cache;
    {
        std::lock_guard<std::mutex> g(mu);
        for (auto& e : cache)
            if (e.table == table && e.others == others && e.ladder == ladder) return e.f;
    }
    FieldIcm f = field_icm(table, others, ladder);
    std::lock_guard<std::mutex> g(mu);
    if (cache.size() >= 16) cache.erase(cache.begin());
    cache.push_back({table, others, ladder, f});
    return f;
}

}  // namespace

NMSpot NMSpot::from_json(const json& j) {
    NMSpot s;
    for (auto& p : j.at("players"))
        s.players.push_back({p.at("id").get<std::string>(), p.at("stack").get<double>(), p.value("bounty", 0.0)});
    s.button = j.at("button").get<std::string>();
    s.me = j.at("me").get<std::string>();
    s.sb = j.at("sb").get<double>(), s.bb = j.at("bb").get<double>(), s.ante = j.value("ante", 0.0);
    s.ante_each = j.value("ante_each", false);
    auto h = j.at("hole").get<std::vector<std::string>>();
    if (h.size() != 2) throw std::invalid_argument("two hole cards");
    s.hole = {h[0], h[1]};
    s.board = j.value("board", std::vector<std::string>{});
    if (j.contains("actions"))
        for (auto& a : j["actions"])
            s.actions.push_back({a.at("player").get<std::string>(), a.value("street", -1), a.at("kind").get<std::string>(),
                                 a.value("to", 0.0), a.value("add", -1.0), a.value("left", -1.0)});
    s.payouts = j.value("payouts", std::vector<double>{});
    s.players_left = j.value("players_left", 0);
    s.field_stacks = j.value("field_stacks", std::vector<double>{});
    s.average_stack = j.value("average_stack", 0.0);
    if (j.contains("exploit") && j["exploit"].is_object())  // {player id: {fold, call, raise}}
        for (auto& [id, t] : j["exploit"].items())
            s.tilts[id] = {std::clamp(t.value("fold", 1.0), 0.1, 10.0), std::clamp(t.value("call", 1.0), 0.1, 10.0),
                           std::clamp(t.value("raise", 1.0), 0.1, 10.0)};
    if (j.contains("shove_rates") && j["shove_rates"].is_object())  // {player id: estimated pre-flop shove rate}
        for (auto& [id, r] : j["shove_rates"].items())
            if (r.is_number()) s.shove_rates[id] = std::clamp(r.get<double>(), 0.0, 1.0);
    if (j.contains("aggression") && j["aggression"].is_object())  // {player id: estimated postflop aggression}
        for (auto& [id, r] : j["aggression"].items())
            if (r.is_number()) s.aggression[id] = std::clamp(r.get<double>(), 0.0, 1.0);
    if (j.contains("open_bet") && j["open_bet"].is_object())  // {player id: estimated rate of betting first postflop}
        for (auto& [id, r] : j["open_bet"].items())
            if (r.is_number()) s.open_bet[id] = std::clamp(r.get<double>(), 0.0, 1.0);
    return s;
}

json NMAdvice::to_json() const {
    json o = json::array();
    for (auto& x : options) {
        o.push_back({{"action", x.action}, {"to", x.to}, {"add", x.add}, {"prob", x.prob}, {"slot", x.slot}, {"label", x.label}});
        if (!std::isnan(x.q)) o.back()["q_bb"] = x.q;
    }
    json j = {{"options", o}, {"value_bb", value_bb}, {"translated", translated}};
    if (!error.empty()) j["error"] = error;
    if (!view.is_null()) j["view"] = view;
    if (searched) j["searched"] = true, j["samples"] = samples, j["ess"] = ess, j["ess_fallback"] = ess_fallback;
    if (shove_read) j["shove_read"] = true;
    if (mined_rules) j["mined_rules"] = mined_rules;
    if (station_read) j["station_read"] = true;
    if (bluffer_read) j["bluffer_read"] = true;
    if (field_players > 0) j["field_players"] = field_players;
    return j;
}

// the early-shove rule for Kestrel's own moves (Rules::early_shove_bb): opponents' replayed moves are not restricted
constexpr double kEarlyShoveBB = 15.0;

NMAdvice ninemax_decide(const Net& net, const NMSpot& sp, const SearchConfig* search) {
    NMAdvice adv;
    const int n = int(sp.players.size());
    if (n < 2 || n > 9) return adv.error = "2 to 9 players", adv;
    if (sp.bb <= 0) return adv.error = "no big blind", adv;
    int b = -1;
    for (int k = 0; k < n; ++k)
        if (sp.players[k].id == sp.button) b = k;
    if (b < 0) return adv.error = "the button is not a seated player", adv;
    // Kestrel's seats: 0 small blind, 1 big blind, then the others with the button last; early seats empty
    std::vector<int> who(9, -1);
    if (n == 2) {
        who[0] = b, who[1] = (b + 1) % n;
    } else {
        who[0] = (b + 1) % n, who[1] = (b + 2) % n;
        for (int k = 0; k < n - 2; ++k) who[9 - (n - 2) + k] = (b + 3 + k) % n;
    }
    auto seat_of = [&](const std::string& id) {
        for (int s = 0; s < 9; ++s)
            if (who[s] >= 0 && sp.players[who[s]].id == id) return s;
        return -1;
    };
    const double scale = double(BB) / sp.bb;
    std::vector<int64_t> stacks(9, 0);
    std::vector<double> up(9, 0.0);  // what rounding up added to each stack, in Kestrel's chips (under one)
    for (int s = 0; s < 9; ++s)
        // rounded up: with a big blind of more than 100 platform chips, a chip or two beyond a call rounded to the call
        // and the player read as all in ("it is not X's turn" on their next move, 2026-12-02); up, they keep a chip
        if (who[s] >= 0) {
            const double exact = sp.players[who[s]].stack * scale;
            stacks[s] = std::max<int64_t>(1, int64_t(std::ceil(exact - 1e-6)));
            up[s] = std::max(0.0, double(stacks[s]) - exact);
        }
    Rules replay = net.info().rules;
    replay.ante_bb = sp.ante / sp.bb;
    if (sp.ante_each) {  // every player has paid the ante: it leaves the stacks and lies in the pot as dead money
        replay.ante_bb = 0;
        const int64_t ante = std::llround(sp.ante * scale);
        for (auto& st : stacks)
            if (st > 0) {
                int64_t paid = std::min(ante, st - 1);
                st -= paid, replay.extra_dead += paid;
            }
    }
    replay.open_limp = true;  // opponents may limp on a platform; the model's own rule is restored for its move
    replay.short_stacks = true;
    TourneyCtx ctx;
    ctx.pay.assign(9, 0.0);
    if (sp.payouts.empty()) ctx.pay[0] = 1.0;
    for (size_t k = 0; k < sp.payouts.size() && k < 9; ++k) ctx.pay[k] = sp.payouts[k];
    if (auto others = field_others(sp); !others.empty()) {  // a multi-table tournament: the table's payouts from ICM over the field
        std::vector<double> table(9, 0.0);
        for (int s = 0; s < 9; ++s)
            if (who[s] >= 0) table[s] = sp.players[who[s]].stack;
        const auto f = cached_field_icm(table, others, sp.payouts.empty() ? std::vector<double>{1.0} : sp.payouts);
        ctx.pay = f.pay;
        adv.field_equity.assign(9, 0.0);
        for (int s = 0; s < 9; ++s) adv.field_equity[s] = f.field[s];
        adv.field_players = int(others.size()) + n;
        if (bounties_of(sp) > 0)  // knockouts: the prizes in the ladder's money, as the bounties are
            for (auto& x : ctx.pay) x *= f.table_scale;
    }
    double bounties = 0;
    for (auto& p : sp.players) bounties += std::max(p.bounty, 0.0);
    if (bounties > 0) {  // knockouts: the prizes and the bounties as shares of all the money at stake
        double total = bounties;
        for (double x : ctx.pay) total += x;
        for (auto& x : ctx.pay) x /= total;
        ctx.bounty.assign(9, 0.0);
        for (int s = 0; s < 9; ++s)
            if (who[s] >= 0) ctx.bounty[s] = std::max(sp.players[who[s]].bounty, 0.0) / total;
    }
    ctx.eq0 = start_equity(std::vector<double>(stacks.begin(), stacks.end()), ctx);
    Table T(stacks, Menu::named(net.info().menu), replay);
    try {  // the board as the platform shows it (the texture inputs); a bad card is reported by the checks below
        for (auto& c : sp.board) T.board.push_back(card_from(c));
    } catch (const std::exception&) {
        T.board.clear();
    }
    const int A = T.menu().A;
    const auto pos = position_names(n);
    json log = json::array();
    auto said = [&](int s, const std::string& what) {
        log.push_back({{"street", T.street()}, {"pos", pos[s]}, {"name", sp.players[who[s]].id}, {"action", what}});
    };
    // the table counts chips over the whole hand; platforms say "to" per street
    std::vector<int64_t> base(9, 0);
    int cur = 0;
    auto sync = [&] {
        if (T.street() != cur) base = T.contrib, cur = T.street();
    };
    std::vector<OppDecision> hist;  // the opponents' decisions as the network saw them, for search's weights
    auto record = [&](int s, int slot, const std::vector<uint8_t>& L) {
        if (search && s != seat_of(sp.me))
            hist.push_back({s, T.street(), slot, features(T, net.info(), &ctx), L});
    };
    for (auto& a : sp.actions) {
        if (T.done()) return adv.error = "the hand is over before all actions were replayed", adv;
        sync();
        int s = seat_of(a.player);
        if (s != T.actor()) return adv.error = "action out of turn by " + a.player, adv;
        if (a.street >= 0 && a.street != T.street())
            return adv.error = a.player + "'s action is on street " + std::to_string(a.street) + ", the table is on " +
                               std::to_string(T.street()),
                   adv;
        std::vector<float> t;
        auto L = T.legal(&t);
        int slot = 1;
        if (a.kind == "fold") {
            slot = L[0] ? 0 : 1;
            said(s, L[0] ? "fold" : "check");
        } else if (a.kind == "check" || a.kind == "call") {
            slot = 1;
            said(s, T.bet > T.contrib[s] ? "call " + bb_str(double(std::min(T.bet, T.avail[s]) - base[s])) : "check");
        } else if (a.kind != "bet" && a.kind != "raise" && a.kind != "allin") {
            return adv.error = "unknown action " + a.kind, adv;
        } else {
            // the platform's own amount: the table state the network reads is then exactly the platform's
            double target = a.add >= 0    ? double(T.contrib[s]) + a.add * scale
                            : a.left >= 0 ? double(T.avail[s]) - a.left * scale
                                          : double(base[s]) + a.to * scale;
            // all-in when the platform says so, or within half a platform chip of it plus what this stack's rounding up
            // added. Not a whole chip for every stack: at 2.5 of Kestrel's chips a platform chip, a raise leaving 2 of
            // them read as all in and the next move was refused ("it is not X's turn"; selftest replay, 2026-12-06)
            const bool allin = a.kind == "allin" || target >= double(T.avail[s]) - 0.5 * scale - up[s] - 1e-6;
            int64_t total = allin ? T.avail[s] : std::llround(target);
            bool on_menu = total == T.avail[s];
            for (int k = 0; k < T.menu().S; ++k) on_menu = on_menu || (L[2 + k] && std::fabs(t[k] - double(total)) <= 0.5);
            adv.translated += !on_menu;
            int near = T.menu().A - 1;  // for search's weights: the menu slot closest to the platform's size
            if (total < T.avail[s]) {
                double gap = INFINITY;
                for (int k = 0; k < T.menu().S; ++k)
                    if (L[2 + k] && std::fabs(t[k] - double(total)) < gap) gap = std::fabs(t[k] - double(total)), near = 2 + k;
            }
            record(s, near, L);
            said(s, total >= T.avail[s] ? "all-in " + bb_str(double(T.avail[s] - base[s]))
                                        : (T.bet > base[s] ? "raise to " : "bet ") + bb_str(double(total - base[s])));
            T.step_to(total);
            continue;
        }
        record(s, slot, L);
        T.step(slot);
    }
    sync();
    const int me = seat_of(sp.me);
    if (T.done() || T.actor() != me) return adv.error = "it is not " + sp.me + "'s turn", adv;
    // the model's own rule for its move (e.g. no open-limping), so its legal moves are those it trained with
    Rules mine = net.info().rules;
    mine.ante_bb = replay.ante_bb, mine.short_stacks = true, mine.extra_dead = replay.extra_dead;
    mine.early_shove_bb = kEarlyShoveBB;  // never shove first in from UTG/UTG+1 with a real stack (table.hpp)
    T.set_rules(mine);
    if (sp.board.size() > 5) return adv.error = "a board has at most 5 cards", adv;
    std::vector<int> cards{card_from(sp.hole[0]), card_from(sp.hole[1])};
    for (auto& c : sp.board) cards.push_back(card_from(c));
    for (size_t a = 0; a < cards.size(); ++a)
        for (size_t b = a + 1; b < cards.size(); ++b)
            if (cards[a] == cards[b]) return adv.error = "a card appears twice in the hole cards and board", adv;
    const int st = T.street(), nb[4] = {0, 3, 4, 5};
    if (int(sp.board.size()) < nb[st]) return adv.error = "the board is shorter than the street needs", adv;
    std::array<int, 4> bk{0, 0, 0, 0};
    for (int s = 0; s <= st; ++s) bk[s] = bucket_of(cards.data(), 2 + nb[s]);
    std::vector<float> t;
    auto L = T.legal(&t);
    auto f = features(T, net.info(), &ctx);
    std::vector<float> lg;
    float v;
    std::vector<float> hidden;
    net.forward(f, bk, st, strength(net.info(), st, bk[st]), lg, v, &hidden);
    adv.embedding = embed_hidden(hidden);
    auto p = net.policy(lg, L);
    adv.value_bb = v;
    int live = 0;
    for (int s = 0; s < 9; ++s) live += who[s] >= 0 && !T.folded[s];
    std::vector<double> q(A, std::nan(""));
    if (search && search->samples > 0 && (st == 0 || live <= 3)) {
        std::vector<int> bd(cards.begin() + 2, cards.begin() + 2 + nb[st]);  // the street's board only
        try {
            SearchConfig sc = *search;
            if (sc.exploit_weight > 0) {  // each opponent's tilt at its Kestrel seat
                sc.tilts.assign(9, OpponentTilt{});
                for (int s = 0; s < 9; ++s)
                    if (who[s] >= 0)
                        if (auto it = sp.tilts.find(sp.players[who[s]].id); it != sp.tilts.end()) sc.tilts[s] = it->second;
            }
            auto r = ninemax_search(net, T, ctx, hist, me, {cards[0], cards[1]}, bd, sc);
            p = r.policy, q = r.q;
            adv.searched = true, adv.samples = r.samples, adv.ess = r.ess, adv.ess_fallback = r.fell_back;
        } catch (const std::invalid_argument&) {  // a spot search cannot deal: the network's own policy
        }
    }
    if (net.info().feat_tourney) {  // measured on tournaments (play_rules.hpp)
        apply_play_rules(T, me, cards[0], cards[1], p, net.info().pro_rules);
        adv.mined_rules = apply_mined_rules(T, me, cards[0], cards[1], strength(net.info(), st, bk[st]), net.info().mined, p);
        if (T.aggressor >= 0 && who[T.aggressor] >= 0)
            if (auto it = sp.shove_rates.find(sp.players[who[T.aggressor]].id); it != sp.shove_rates.end())
                adv.shove_read = apply_shove_read(T, me, strength(net.info(), 0, bk[0]), it->second, p);
        std::vector<char> station(9, 0);
        for (int s = 0; s < 9; ++s)
            if (who[s] >= 0 && s != me)
                if (auto it = sp.aggression.find(sp.players[who[s]].id); it != sp.aggression.end())
                    station[s] = is_station(it->second);
        adv.station_read = apply_station_read(T, me, strength(net.info(), st, bk[st]), station, p);
        std::vector<char> bluffer(9, 0);
        for (int s = 0; s < 9; ++s)
            if (who[s] >= 0 && s != me)
                if (auto it = sp.open_bet.find(sp.players[who[s]].id); it != sp.open_bet.end()) bluffer[s] = is_bluffer(it->second);
        adv.bluffer_read = apply_bluffer_read(T, me, strength(net.info(), st, bk[st]), bluffer, p);
    }
    json seats = json::array();
    for (int s = 0; s < 9; ++s) {
        if (who[s] < 0) continue;
        seats.push_back({{"seat", s}, {"pos", pos[s]}, {"name", sp.players[who[s]].id},
                         {"stack_bb", double(T.avail[s] - T.contrib[s]) / BB}, {"in_bb", double(T.contrib[s]) / BB},
                         {"folded", bool(T.folded[s])}, {"allin", bool(T.allin[s])}, {"icm", ctx.eq0[s]},
                         {"bounty", s < int(ctx.bounty.size()) ? ctx.bounty[s] : 0.0},
                         {"field_icm", adv.field_equity.empty() ? json(nullptr) : json(adv.field_equity[s])},
                         {"hole", s == me ? json{sp.hole[0], sp.hole[1]} : json(nullptr)}, {"you", s == me}});
    }
    const double pot = double(std::accumulate(T.contrib.begin(), T.contrib.end(), int64_t(0)) + T.dead) / BB;
    adv.view = {{"seats", seats}, {"actor", me}, {"pos", pos[me]}, {"name", sp.me}, {"street", st},
                {"pot_bb", pot}, {"board", sp.board}, {"log", log}, {"players_left", n}};
    const int64_t to_call = T.bet - T.contrib[me];
    for (int a = 0; a < A; ++a) {
        if (!L[a]) continue;  // every legal move, those the model never plays included (probability 0)
        NMOption o;
        o.slot = a, o.prob = p[a], o.q = q[a];
        int64_t total = T.contrib[me];
        if (a == 0) o.action = "fold";
        else if (a == 1) o.action = to_call ? "call" : "check", total = std::min(T.bet, T.avail[me]);
        else if (a == A - 1) o.action = "allin", total = T.avail[me];
        else o.action = "raise", total = int64_t(t[a - 2]);
        o.label = a == 0 ? "fold" : a == 1 ? (to_call ? "call " + bb_str(double(total - base[me])) : "check")
                : a == A - 1 ? "all-in " + bb_str(double(total - base[me]))
                             : (T.bet > base[me] ? "raise to " : "bet ") + bb_str(double(total - base[me]));
        o.to = double(total - base[me]) / scale;
        o.add = double(total - T.contrib[me]) / scale;
        adv.options.push_back(o);
    }
    return adv;
}

}  // namespace kestrel
