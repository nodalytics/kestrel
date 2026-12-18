#include "kestrel/ninemax_search.hpp"

#include <algorithm>
#include <cmath>
#include <limits>
#include <numeric>
#include <random>
#include <stdexcept>

#include "kestrel/buckets.hpp"
#include "kestrel/icm.hpp"

extern "C" int evaluate_7cards(int a, int b, int c, int d, int e, int f, int g);

namespace kestrel {

namespace {

constexpr int kNet = 0, kFold = 1, kCall = 2, kRaise = 3;

// the network's probabilities tilted towards one kind of move (fold slot 0, call slot 1, raises 2+), renormalised
void tilt(float* p, int A, int kind, double factor) {
    if (kind == kNet) return;
    double z = 0;
    for (int a = 0; a < A; ++a) {
        bool hit = (kind == kFold && a == 0) || (kind == kCall && a == 1) || (kind == kRaise && a >= 2);
        if (hit) p[a] = float(p[a] * factor);
        z += p[a];
    }
    if (z > 0)
        for (int a = 0; a < A; ++a) p[a] = float(p[a] / z);
}

// the policy from logits and the legal mask, in place
void softmax_legal(float* lg, const uint8_t* legal, int A) {
    float mx = -INFINITY;
    for (int a = 0; a < A; ++a)
        if (legal[a]) mx = std::max(mx, lg[a]);
    double z = 0;
    for (int a = 0; a < A; ++a) z += lg[a] = legal[a] ? std::exp(lg[a] - mx) : 0.0f;
    for (int a = 0; a < A; ++a) lg[a] = float(lg[a] / z);
}

struct Deal {
    std::array<int, 5> board{};          // the whole board: the cards shown, then this deal's
    std::vector<std::array<int, 4>> bk;  // every seat's buckets, pre-flop .. river
    std::vector<int> rank;               // every seat's showdown rank (lower wins)
};

}  // namespace

SearchResult ninemax_search(const Net& net, const Table& T, const TourneyCtx& ctx, const std::vector<OppDecision>& hist,
                            int hero, const std::array<int, 2>& hole, const std::vector<int>& board,
                            const SearchConfig& cfg) {
    const NetInfo& info = net.info();
    const int P = T.P(), A = T.menu().A, N = std::clamp(cfg.samples, 16, 4096), nf = info.nfeat;
    std::mt19937_64 rng(cfg.seed);
    SearchResult res;
    res.samples = N;

    // 1. deals: the opponents' cards and the rest of the board, everything else known
    std::vector<int> deck;
    for (int c = 0; c < 52; ++c)
        if (c != hole[0] && c != hole[1] && std::find(board.begin(), board.end(), c) == board.end()) deck.push_back(c);
    // the cards must be distinct and the deck must hold every unknown card (the caller checks; this is the last guard)
    std::vector<int> known{hole[0], hole[1]};
    known.insert(known.end(), board.begin(), board.end());
    for (size_t a = 0; a < known.size(); ++a) {
        if (known[a] < 0 || known[a] > 51) throw std::invalid_argument("search: a card out of range");
        for (size_t b = a + 1; b < known.size(); ++b)
            if (known[a] == known[b]) throw std::invalid_argument("search: a card appears twice");
    }
    int seated = 0;
    for (int s = 0; s < P; ++s) seated += T.seated[s] != 0;
    if (board.size() > 5 || hero < 0 || hero >= P || !T.seated[hero] ||
        deck.size() < (5 - board.size()) + 2 * size_t(std::max(seated - 1, 0)))
        throw std::invalid_argument("search: the spot cannot be dealt");
    const int K = N * std::clamp(cfg.oversample, 1, 64);  // candidate deals, resampled to N after the weights
    std::vector<Deal> deals(K);
    for (int n = 0; n < K; ++n) {
        std::vector<int> d = deck;
        std::shuffle(d.begin(), d.end(), rng);
        size_t at = 0;
        std::array<int, 5> full{};
        for (size_t k = 0; k < 5; ++k) full[k] = k < board.size() ? board[k] : d[at++];
        Deal& D = deals[n];
        D.board = full;
        D.bk.assign(P, {0, 0, 0, 0});
        D.rank.assign(P, std::numeric_limits<int>::max());
        for (int s = 0; s < P; ++s) {
            if (!T.seated[s]) continue;
            int c[7];
            if (s == hero) c[0] = hole[0], c[1] = hole[1];
            else c[0] = d[at++], c[1] = d[at++];
            for (int k = 0; k < 5; ++k) c[2 + k] = full[k];
            D.bk[s] = {bucket_of(c, 2), bucket_of(c, 5), bucket_of(c, 6), bucket_of(c, 7)};
            D.rank[s] = evaluate_7cards(c[0], c[1], c[2], c[3], c[4], c[5], c[6]);
        }
    }

    // 2. weights: how likely the network was to take each opponent's actual moves with that deal's cards
    std::vector<double> logw(K, 0.0);
    {
        std::vector<float> F(size_t(K) * nf), st(K), lg(size_t(K) * A);
        std::vector<int> bk(size_t(K) * 4), street(K);
        for (auto& h : hist) {
            for (int n = 0; n < K; ++n) {
                std::copy(h.feat.begin(), h.feat.end(), F.begin() + size_t(n) * nf);
                for (int k = 0; k < 4; ++k) bk[n * 4 + k] = deals[n].bk[h.seat][k];
                street[n] = h.street, st[n] = strength(info, h.street, deals[n].bk[h.seat][h.street]);
            }
            net.forward_batch(K, F.data(), bk.data(), street.data(), st.data(), lg.data(), nullptr);
            for (int n = 0; n < K; ++n) {
                float* p = lg.data() + size_t(n) * A;
                softmax_legal(p, h.legal.data(), A);
                logw[n] += std::log(std::max(double(p[h.slot]), 1e-12));
            }
        }
    }
    const double mx = *std::max_element(logw.begin(), logw.end());
    std::vector<double> w(K);
    double z = 0, z2 = 0;
    for (int n = 0; n < K; ++n) z += w[n] = std::exp(logw[n] - mx);
    for (auto& x : w) x /= z, z2 += x * x;
    res.ess = std::min(1.0 / z2, double(N));  // the distinct deals the rollouts can rest on
    if (K > N) {  // systematic resampling: N deals in proportion to the weights, each then of weight 1 / N
        std::vector<Deal> kept(N);
        const double u0 = std::uniform_real_distribution<double>(0, 1)(rng) / N;
        double cum = w[0];
        int j = 0;
        for (int i = 0; i < N; ++i) {
            const double pos = u0 + double(i) / N;
            while (cum < pos && j < K - 1) cum += w[++j];
            kept[i] = deals[j];
        }
        deals.swap(kept);
        w.assign(N, 1.0 / N);
    }

    // 3. every legal move on every deal (four times with continuation strategies), played out in lockstep
    std::vector<float> targets;
    const auto L = T.legal(&targets);
    std::vector<int> moves;
    for (int a = 0; a < A; ++a)
        if (L[a]) moves.push_back(a);
    const int C0 = cfg.robust ? 4 : 1, M = int(moves.size());
    const bool exploit = cfg.exploit_weight > 0 && int(cfg.tilts.size()) >= P;
    const int C = C0 + (exploit ? 1 : 0);  // continuation C0: the opponents as their profiles say (exploitation)
    const size_t R = size_t(M) * C * N;  // row r: move r / (C N), continuation (r / N) % C, deal r % N
    std::vector<Table> tabs(R, T);
    for (size_t r = 0; r < R; ++r) {
        tabs[r].board.assign(deals[r % N].board.begin(), deals[r % N].board.end());  // its deal's future cards
        tabs[r].step(moves[r / (size_t(C) * N)]);
    }
    double chips = 0;
    for (int s = 0; s < P; ++s) chips += double(T.stack[s]);
    const bool tourney = !ctx.pay.empty();
    const std::vector<double> st0(T.stack.begin(), T.stack.end());
    const std::vector<double> eq0 = tourney ? start_equity(st0, ctx) : std::vector<double>(P, 0.0);
    constexpr size_t kChunk = 2048;
    std::vector<size_t> live;
    std::vector<float> F, st, lg;
    std::vector<int> bk, street;
    std::uniform_real_distribution<double> u01(0, 1);
    std::vector<double> draw(N);  // common random numbers: this step's uniform for each deal
    std::mt19937_64 roll(cfg.rollout_seed ? cfg.rollout_seed : cfg.seed * 0x9E3779B97F4A7C15ULL + 1);
    for (int guard = 0; guard < 200; ++guard) {
        live.clear();
        for (size_t r = 0; r < R; ++r)
            if (!tabs[r].done()) live.push_back(r);
        if (live.empty()) break;
        if (cfg.crn)
            for (auto& x : draw) x = u01(roll);
        for (size_t c0 = 0; c0 < live.size(); c0 += kChunk) {
            const int B = int(std::min(kChunk, live.size() - c0));
            F.resize(size_t(B) * nf), st.resize(B), lg.resize(size_t(B) * A), bk.resize(size_t(B) * 4), street.resize(B);
            std::vector<std::vector<uint8_t>> legal(B);
#pragma omp parallel for schedule(dynamic, 16)
            for (int i = 0; i < B; ++i) {
                const Table& U = tabs[live[c0 + i]];
                const Deal& D = deals[live[c0 + i] % N];
                const int s = U.actor();
                auto f = features(U, info, tourney ? &ctx : nullptr);
                std::copy(f.begin(), f.end(), F.begin() + size_t(i) * nf);
                legal[i] = U.legal();
                for (int k = 0; k < 4; ++k) bk[i * 4 + k] = D.bk[s][k];
                street[i] = U.street(), st[i] = strength(info, U.street(), D.bk[s][U.street()]);
            }
            net.forward_batch(B, F.data(), bk.data(), street.data(), st.data(), lg.data(), nullptr);
            for (int i = 0; i < B; ++i) {
                const size_t r = live[c0 + i];
                Table& U = tabs[r];
                float* p = lg.data() + size_t(i) * A;
                softmax_legal(p, legal[i].data(), A);
                const int cont = int((r / N) % C);
                if (U.actor() != hero && cont < C0) tilt(p, A, cont, cfg.bias);
                if (U.actor() != hero && cont == C0) {  // this opponent as its profile says
                    const OpponentTilt& o = cfg.tilts[U.actor()];
                    double z = 0;
                    for (int a = 0; a < A; ++a) {
                        p[a] = float(p[a] * (a == 0 ? o.fold : a == 1 ? o.call : o.raise));
                        z += p[a];
                    }
                    if (z > 0)
                        for (int a = 0; a < A; ++a) p[a] = float(p[a] / z);
                }
                double x = cfg.crn ? draw[r % N] : u01(cfg.rollout_seed ? roll : rng), acc = 0;
                int pick = 1;
                for (int a = 0; a < A; ++a)
                    if (legal[i][a] && (acc += p[a]) >= x) {
                        pick = a;
                        break;
                    }
                if (!legal[i][pick])
                    for (int a = 0; a < A; ++a)
                        if (legal[i][a]) pick = a;
                U.step(pick);
            }
        }
    }

    // 4. each move's value: the weighted mean result over the deals (the worst continuation, robust)
    res.q.assign(A, std::numeric_limits<double>::quiet_NaN());
    for (int m = 0; m < M; ++m) {
        double worst = std::numeric_limits<double>::infinity(), profiled = 0;
        for (int c = 0; c < C; ++c) {
            double v = 0;
            for (int n = 0; n < N; ++n) {
                const Table& U = tabs[(size_t(m) * C + c) * N + n];
                auto pay = U.payoffs(deals[n].rank);
                double r;
                if (tourney) {
                    r = (end_equity(st0, pay, ctx, U.contrib, U.folded, deals[n].rank)[hero] - eq0[hero]) * chips / double(BB);
                } else {
                    r = pay[hero] / double(BB);
                }
                v += w[n] * r;
            }
            if (c < C0) worst = std::min(worst, v);
            else profiled = v;
        }
        res.q[moves[m]] = exploit ? (1 - cfg.exploit_weight) * worst + cfg.exploit_weight * profiled : worst;
    }
    if (res.ess < cfg.min_ess * N) {  // too few effective deals: the values are noise, keep the network's policy
        std::array<int, 4> hb{0, 0, 0, 0};
        const int s0 = T.street();
        for (int k = 0; k <= s0; ++k) hb[k] = deals[0].bk[hero][k];  // the hero's cards are the same in every deal
        std::vector<float> out;
        float v;
        net.forward(features(T, info, tourney ? &ctx : nullptr), hb, s0, strength(info, s0, hb[s0]), out, v);
        res.policy = net.policy(out, L);
        res.fell_back = true;
        return res;
    }
    int best = moves[0];
    for (int a : moves)
        if (res.q[a] > res.q[best]) best = a;
    res.policy.assign(A, 0.0f);
    res.policy[best] = 1.0f;  // greedy: the tested version
    return res;
}

}  // namespace kestrel
