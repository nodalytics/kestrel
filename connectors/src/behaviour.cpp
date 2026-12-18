#include "kestrel/behaviour.hpp"

#include <algorithm>
#include <cmath>
#include <map>
#include <numeric>
#include <set>

namespace kestrel {

namespace {

using Mat = std::vector<std::vector<double>>;

// logit p_ab = r_a + c_b for a players x players table of x successes in n trials, by Newton steps on each set in
// turn (200, as the research script); e and v get the expected successes and their variances
void main_effects(const Mat& x, const Mat& n, Mat& e, Mat& v) {
    const size_t k = x.size();
    std::vector<double> r(k, 0.0), c(k, 0.0);
    auto prob = [&](size_t a, size_t b) { return 1.0 / (1.0 + std::exp(-(r[a] + c[b]))); };
    for (int it = 0; it < 200; ++it) {
        std::vector<double> num(k, 0.0), den(k, 0.0);
        for (size_t a = 0; a < k; ++a)
            for (size_t b = 0; b < k; ++b) {
                const double p = prob(a, b);
                num[a] += x[a][b] - n[a][b] * p, den[a] += n[a][b] * p * (1 - p);
            }
        for (size_t a = 0; a < k; ++a) r[a] += num[a] / std::max(den[a], 1e-9);
        std::fill(num.begin(), num.end(), 0.0), std::fill(den.begin(), den.end(), 0.0);
        for (size_t a = 0; a < k; ++a)
            for (size_t b = 0; b < k; ++b) {
                const double p = prob(a, b);
                num[b] += x[a][b] - n[a][b] * p, den[b] += n[a][b] * p * (1 - p);
            }
        for (size_t b = 0; b < k; ++b) c[b] += num[b] / std::max(den[b], 1e-9);
    }
    e.assign(k, std::vector<double>(k)), v.assign(k, std::vector<double>(k));
    for (size_t a = 0; a < k; ++a)
        for (size_t b = 0; b < k; ++b) {
            const double p = prob(a, b);
            e[a][b] = n[a][b] * p, v[a][b] = n[a][b] * p * (1 - p);
        }
}

std::vector<double> holm(const std::vector<double>& ps) {
    std::vector<size_t> order(ps.size());
    std::iota(order.begin(), order.end(), 0);
    std::stable_sort(order.begin(), order.end(), [&](size_t a, size_t b) { return ps[a] < ps[b]; });
    std::vector<double> adj(ps.size(), 0.0);
    double run = 0;
    for (size_t r = 0; r < order.size(); ++r) {
        run = std::max(run, std::min(1.0, double(ps.size() - r) * ps[order[r]]));
        adj[order[r]] = run;
    }
    return adj;
}

bool aggressive(const std::string& kind) { return kind == "bet" || kind == "raise" || kind == "allin"; }

}  // namespace

std::vector<SoftPlayPair> soft_play(const std::vector<nlohmann::json>& tables, const std::string& me) {
    std::set<std::string> seen;
    for (auto& t : tables)
        for (auto& p : t.value("players", nlohmann::json::array()))
            if (p.is_string() && p.get<std::string>() != me) seen.insert(p.get<std::string>());
    const std::vector<std::string> names(seen.begin(), seen.end());  // sorted, as the research script
    std::map<std::string, size_t> idx;
    for (size_t k = 0; k < names.size(); ++k) idx[names[k]] = k;
    const size_t K = names.size();
    Mat ax(K, std::vector<double>(K, 0.0)), an = ax, fx = ax, fn = ax;
    for (auto& t : tables) {
        std::vector<std::string> players;
        for (auto& p : t.value("players", nlohmann::json::array()))
            if (p.is_string()) players.push_back(p.get<std::string>());
        std::set<std::string> folded;
        std::string last_aggr;  // empty: nobody has bet this street
        int street_now = 0;
        for (auto& a : t.value("actions", nlohmann::json::array())) {
            if (!a.is_array() || a.size() < 3 || !a[0].is_string() || !a[1].is_number() || !a[2].is_string()) continue;
            const std::string p = a[0], kind = a[2];
            const int street = a[1];
            if (street != street_now) street_now = street, last_aggr.clear();
            auto ip = idx.find(p);
            if (street >= 1 && p != me && ip != idx.end()) {
                for (auto& b : players) {
                    auto ib = idx.find(b);
                    if (b == p || b == me || folded.count(b) || ib == idx.end()) continue;
                    an[ip->second][ib->second] += 1;
                    ax[ip->second][ib->second] += aggressive(kind);
                }
                auto il = idx.find(last_aggr);
                if (!last_aggr.empty() && last_aggr != p && last_aggr != me && il != idx.end()) {
                    fn[ip->second][il->second] += 1;
                    fx[ip->second][il->second] += kind == "fold";
                }
            }
            if (kind == "fold") folded.insert(p);
            if (aggressive(kind)) last_aggr = p;
        }
    }
    Mat ea, va, ef, vf;
    main_effects(ax, an, ea, va);
    main_effects(fx, fn, ef, vf);
    std::vector<SoftPlayPair> pairs;
    for (size_t i = 0; i < K; ++i)
        for (size_t j = i + 1; j < K; ++j) {
            const std::pair<size_t, size_t> cells[2] = {{i, j}, {j, i}};
            SoftPlayPair r;
            r.a = names[i], r.b = names[j];
            double sax = 0, san = 0, sea = 0, sfx = 0, sfn = 0, sef = 0, za = -1e300, zf = 1e300;
            for (auto [x, y] : cells) {
                sax += ax[x][y], san += an[x][y], sea += ea[x][y], sfx += fx[x][y], sfn += fn[x][y], sef += ef[x][y];
                za = std::max(za, (ax[x][y] - ea[x][y]) / std::sqrt(std::max(va[x][y], 1e-9)));
                zf = std::min(zf, fn[x][y] >= 10 ? (fx[x][y] - ef[x][y]) / std::sqrt(std::max(vf[x][y], 1e-9)) : 0.0);
            }
            r.n = int(san), r.nf = int(sfn);
            r.aggression = sax / std::max(san, 1.0), r.aggression_expected = sea / std::max(san, 1.0);
            r.fold = sfx / std::max(sfn, 1.0), r.fold_expected = sef / std::max(sfn, 1.0);
            r.z_aggression = za, r.z_fold = zf;
            const double score = std::max(-za, zf);  // the stronger of the two signs of soft play, each in both directions
            r.p = std::min(1.0, std::erfc(score / std::sqrt(2.0)));
            pairs.push_back(r);
        }
    std::vector<double> ps;
    for (auto& r : pairs) ps.push_back(r.p);
    auto h = holm(ps);
    for (size_t k = 0; k < pairs.size(); ++k) pairs[k].holm = h[k];
    std::stable_sort(pairs.begin(), pairs.end(), [](auto& x, auto& y) { return x.p < y.p; });
    return pairs;
}

nlohmann::json to_json(const std::vector<SoftPlayPair>& pairs, double alpha) {
    nlohmann::json out = nlohmann::json::array();
    for (auto& r : pairs)
        out.push_back({{"pair", r.a + " + " + r.b}, {"players", {r.a, r.b}}, {"aggression", r.aggression},
                       {"aggression_expected", r.aggression_expected}, {"fold_to_partner", r.fold},
                       {"fold_expected", r.fold_expected}, {"n", r.n}, {"nf", r.nf}, {"z_aggression", r.z_aggression},
                       {"z_fold", r.z_fold}, {"p", r.p}, {"holm", r.holm}, {"flagged", r.holm < alpha}});
    return out;
}

}  // namespace kestrel
