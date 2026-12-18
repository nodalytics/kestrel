#include "kestrel/net.hpp"

#include "kestrel/icm.hpp"

#include <algorithm>
#include <map>
#include <mutex>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <fstream>
#include <limits>
#include <numeric>
#include <stdexcept>

#include <nlohmann/json.hpp>

namespace kestrel {

namespace {

float half_to_float(uint16_t h) {
    uint32_t sign = uint32_t(h & 0x8000) << 16, exp = (h >> 10) & 0x1f, man = h & 0x3ff, bits;
    if (exp == 0) {
        if (man == 0) {
            bits = sign;
        } else {
            exp = 127 - 15 + 1;
            while (!(man & 0x400)) man <<= 1, --exp;
            bits = sign | (exp << 23) | ((man & 0x3ff) << 13);
        }
    } else if (exp == 31) {
        bits = sign | 0x7f800000 | (man << 13);
    } else {
        bits = sign | ((exp + 127 - 15) << 23) | (man << 13);
    }
    float f;
    std::memcpy(&f, &bits, 4);
    return f;
}

void linear(const std::vector<float>& w, const std::vector<float>& b, int out, int in, const float* x, float* y) {
    for (int o = 0; o < out; ++o) {
        const float* r = w.data() + size_t(o) * in;
        float s = 0;
        for (int k = 0; k < in; ++k) s += r[k] * x[k];
        y[o] = s + b[o];
    }
}

void layernorm(const std::vector<float>& w, const std::vector<float>& b, const float* x, float* y, int n) {
    double m = 0, v = 0;
    for (int k = 0; k < n; ++k) m += x[k];
    m /= n;
    for (int k = 0; k < n; ++k) v += (x[k] - m) * (x[k] - m);
    v /= n;
    float inv = float(1.0 / std::sqrt(v + 1e-5));
    for (int k = 0; k < n; ++k) y[k] = (x[k] - float(m)) * inv * w[k] + b[k];
}

}

float strength(const NetInfo& info, int street, int bucket) {
    if (street == 0) return info.pre_strength[std::min(bucket, 168)];
    return float(bucket) / float(info.buckets - 1);
}

std::vector<float> features(const Table& T, const NetInfo& info, const TourneyCtx* ctx) {
    const int P = T.P(), i = T.actor();
    if (i < 0) throw std::logic_error("features: the hand is over");
    std::vector<float> f;
    f.reserve(info.nfeat);
    auto push = [&](double x) { f.push_back(float(x)); };
    std::vector<float> c(P);
    for (int j = 0; j < P; ++j) c[j] = float(T.contrib[j]);
    float pot = std::accumulate(c.begin(), c.end(), 0.0f) + float(T.dead);
    float mine = c[i], bet = float(T.bet), to_call = bet - mine;
    float left = float(T.avail[i]) - mine;
    for (int j = 0; j < P; ++j) push(j == i);
    for (int s = 0; s < 4; ++s) push(s == T.street());
    int n_live = 0, n_allin = 0, n_need = 0;
    auto need = T.needs();
    for (int j = 0; j < P; ++j) n_live += !T.folded[j], n_allin += T.allin[j], n_need += need[j];
    push(pot / float(P * STACK));
    push(to_call / std::max(pot + to_call, 1.0f));
    push(mine / float(STACK));
    push(left / float(STACK));
    push(std::min(left / std::max(pot, 1.0f), 20.0f) / 20.0f);
    push(float(T.raises) / 4.0f);
    push(float(T.pre_raises) / 4.0f);
    push(float(n_live) / P);
    push(float(n_allin) / P);
    push(float(n_need) / P);
    std::vector<int> rel(P - 1);
    for (int k = 0; k < P - 1; ++k) rel[k] = (i + 1 + k) % P;
    for (int r : rel) push(!T.folded[r]);
    for (int r : rel) push(T.allin[r]);
    for (int r : rel) push(c[r] / float(STACK));
    for (int r : rel) push(T.acted[r]);
    for (int r : rel) push(r == T.aggressor);
    if (info.feat_stacks || info.feat_tourney) {
        std::vector<float> behind(P);
        for (int j = 0; j < P; ++j) behind[j] = float(T.avail[j]) - c[j];
        push(std::log(float(T.avail[i]) / float(BB)) / std::log(200.0f));
        for (int r : rel) push(std::clamp(behind[r] / float(STACK), 0.0f, 3.0f));
        float opp = 0;
        bool any = false;
        for (int j = 0; j < P; ++j) {
            float x = (!T.folded[j] && j != i) ? behind[j] : 0.0f;
            opp = any ? std::max(opp, x) : x, any = true;
        }
        push(std::clamp(std::min(left, opp) / float(STACK), 0.0f, 3.0f));
    }
    if (info.feat_tourney) {
        if (!ctx) throw std::invalid_argument("features: a tournament network needs payouts and ICM equities");
        for (int j = 0; j < P; ++j) push(float(ctx->pay[j]) * P);
        if (info.feat_bounty > 0) {  // every seat's bounty, mine first
            auto b = [&](int j) { return j < int(ctx->bounty.size()) ? float(ctx->bounty[j]) * P : 0.0f; };
            push(b(i));
            for (int r : rel) push(b(r));
        }
        push(float(ctx->eq0[i]) * P);
        for (int r : rel) push(float(ctx->eq0[r]) * P);
        float tot = 0;
        for (int j = 0; j < P; ++j) tot += float(T.stack[j]);
        float share = std::max(float(T.stack[i]) / tot, 1e-6f);
        push(std::clamp(float(ctx->eq0[i]) / share, 0.0f, 5.0f));
    }
    if (info.feat_texture) {  // the betting so far per street, then the board's texture (research board_texture)
        for (int s = 0; s < 4; ++s)
            for (int k = 0; k < 3; ++k) push(std::min(float(T.hist[s][k]) / 4.0f, 1.0f));
        const int shown = std::array<int, 4>{0, 3, 4, 5}[T.street()];
        if (int(T.board.size()) < shown)
            throw std::invalid_argument("features: a texture network needs the board cards (Table::board)");
        int rc[13] = {0}, sc[4] = {0}, top = -1;
        for (int k = 0; k < shown; ++k) ++rc[T.board[k] / 4], ++sc[T.board[k] % 4], top = std::max(top, T.board[k] / 4);
        int present[14], distinct = 0, pair = 0, trips = 0, broad = 0, smax = 0, win = 0;
        present[0] = rc[12] > 0;  // the ace also low
        for (int r = 0; r < 13; ++r)
            present[r + 1] = rc[r] > 0, distinct += rc[r] > 0, pair |= rc[r] >= 2, trips |= rc[r] >= 3;
        for (int r = 8; r < 13; ++r) broad += rc[r];
        for (int u = 0; u < 4; ++u) smax = std::max(smax, sc[u]);
        for (int w = 0; w + 5 <= 14; ++w) {
            int n = 0;
            for (int q = 0; q < 5; ++q) n += present[w + q];
            win = std::max(win, n);
        }
        const float on = shown > 0 ? 1.0f : 0.0f;
        push(on * smax / 5.0f), push(on * pair), push(on * trips), push(on * distinct / 5.0f), push(on * win / 5.0f);
        push(on * std::max(top, 0) / 12.0f), push(on * broad / 5.0f);
    }
    if (info.feat_seat_angles) {  // (cos, sin) of 2 pi k / n, k the position among the n seated from the button
        int n = 0;
        for (int j = 0; j < P; ++j) n += T.stack[j] > 0;
        std::vector<float> cs(P, 0.0f), sn(P, 0.0f);
        int rank = 0;
        for (int j = 0; j < P; ++j) {
            if (T.stack[j] <= 0) continue;
            const int k = n == 2 ? rank : (rank + 1) % n;  // the button 0 (heads-up: the small blind)
            const float ang = 2.0f * 3.14159265358979f * float(k) / float(n);
            cs[j] = std::cos(ang), sn[j] = std::sin(ang);
            ++rank;
        }
        push(cs[i]), push(sn[i]);
        for (int r : rel) push(cs[r]), push(sn[r]);
    }
    if (info.history > 0) {  // the hand as tokens: its last actions, then every seat (research history_tokens)
        const int H = info.history, nev = int(T.ev.size());
        for (int k = 0; k < H; ++k) {  // the last H actions, oldest first, empty slots first (all zero)
            const int idx = nev - H + k;
            if (idx < 0) {
                for (int q = 0; q < 9; ++q) push(0.0);
                continue;
            }
            const auto& e = T.ev[idx];
            const int r = ((int(e[0]) - i - 1) % P + P) % P;  // 0 .. P-2 the others after me, P-1 me
            const int kind = int(e[2]);
            push(1.0), push(float(r) / float(P - 1)), push(r == P - 1), push(e[1] / 3.0f);
            for (int q = 0; q < 4; ++q) push(kind == q);
            push(std::min(e[3] / 10.0f, 1.0f));
        }
        int n = 0;
        for (int j = 0; j < P; ++j) n += T.stack[j] > 0;
        std::vector<float> cs(P, 0.0f), sn(P, 0.0f);
        for (int j = 0, rank = 0; j < P; ++j) {
            if (T.stack[j] <= 0) continue;
            const int k = n == 2 ? rank : (rank + 1) % n;
            const float ang = 2.0f * 3.14159265358979f * float(k) / float(n);
            cs[j] = std::cos(ang), sn[j] = std::sin(ang);
            ++rank;
        }
        std::vector<int> order(rel);
        order.push_back(i);  // the others after me, then me
        for (int q = 0; q < P; ++q) {
            const int j = order[q];
            const float on = T.stack[j] > 0 ? 1.0f : 0.0f;
            const float eq = ctx && j < int(ctx->eq0.size()) ? float(ctx->eq0[j]) * P : 0.0f;
            const float behind = std::clamp((float(T.avail[j]) - c[j]) / float(STACK), 0.0f, 3.0f);
            const float v[12] = {1.0f, float(j == i), float(q) / float(P - 1), float(!T.folded[j]), float(T.allin[j]),
                                 c[j] / float(STACK), behind, eq, float(T.acted[j]), float(j == T.aggressor), cs[j], sn[j]};
            for (float x : v) push(x * on);
        }
    }
    std::vector<float> t;
    auto L = T.legal(&t);
    const int S = T.menu().S, A = T.menu().A;
    std::vector<float> frac(S);
    for (int k = 0; k < S; ++k) frac[k] = std::clamp((t[k] - bet) / std::max(pot, 1.0f), 0.0f, 10.0f) / 10.0f;
    if (info.size_head) {  // fold, call, all-in legal; any raise; the smallest and largest legal raise; sizes; flags
        push(L[0]), push(L[1]), push(L[A - 1]);
        bool anyr = false;
        float lo = 9.0f, hi = -9.0f;
        for (int k = 0; k < S; ++k)
            if (L[2 + k]) anyr = true, lo = std::min(lo, frac[k]), hi = std::max(hi, frac[k]);
        push(anyr), push(anyr ? lo : 0.0f), push(anyr ? hi : 0.0f);
        for (int k = 0; k < S; ++k) push(frac[k] * float(L[2 + k]));
        for (int k = 0; k < S; ++k) push(L[2 + k]);
    } else {
        for (auto x : L) push(x);
        for (int k = 0; k < S; ++k) push(frac[k] * float(L[2 + k]));
    }
    if (int(f.size()) != info.nfeat)
        throw std::logic_error("features: " + std::to_string(f.size()) + " features, the network reads " +
                               std::to_string(info.nfeat));
    return f;
}

Net::Net(const std::string& dir) {
    std::ifstream jf(dir + "/net.json");
    if (!jf) throw std::runtime_error("no " + dir + "/net.json");
    nlohmann::json j = nlohmann::json::parse(jf);
    info_.nfeat = j["nfeat"], info_.actions = j["actions"], info_.buckets = j["buckets"];
    info_.players = j.value("players", 9);
    info_.menu = j["menu"];
    info_.rules.ante_bb = j.value("ante_bb", 0.0);
    info_.rules.open_limp = j.value("open_limp", true);
    info_.rules.rake = j.value("rake", 0.0);
    info_.rules.rake_cap_bb = j.value("rake_cap_bb", 0.0);
    info_.feat_stacks = j["features"].value("stacks", false);
    info_.feat_tourney = j["features"].value("tourney", false);
    info_.feat_bounty = j["features"].value("bounty", 0.0);
    info_.feat_seat_angles = j["features"].value("seat_angles", false);
    info_.pre_strength = j["pre_strength"].get<std::vector<float>>();
    info_.size_head = j.value("size_head", false);
    info_.nbase = j.value("nbase", 0);
    info_.arch = j.value("arch", std::string("mlp"));
    info_.history = j["features"].value("history", 0);
    info_.ctx_heads = j.value("ctx_heads", 4);
    info_.feat_texture = j["features"].value("texture", false);
    const std::string rules = j.value("play_rules", std::string("standard"));
    if (rules != "standard" && rules != "pro") throw std::runtime_error("net.json: unknown play_rules " + rules);
    info_.pro_rules = rules == "pro";
    if (j.contains("mined_rules")) info_.mined = parse_mined_rules(j["mined_rules"].dump());
    if (info_.arch != "mlp" && info_.arch != "sets" && info_.arch != "attn")
        throw std::runtime_error("net.json: unknown arch " + info_.arch);
    if (info_.arch == "attn" && info_.history <= 0) throw std::runtime_error("net.json: arch attn without history inputs");

    std::ifstream bf(dir + "/net.bin", std::ios::binary);
    if (!bf) throw std::runtime_error("no " + dir + "/net.bin");
    auto read = [&](size_t n) {
        std::vector<uint16_t> h(n);
        bf.read(reinterpret_cast<char*>(h.data()), std::streamsize(n * 2));
        if (!bf) throw std::runtime_error("net.bin is shorter than net.json says");
        std::vector<float> r(n);
        for (size_t k = 0; k < n; ++k) r[k] = half_to_float(h[k]);
        return r;
    };
    int nblocks = 0;
    for (auto& t : j["tensors"]) {
        std::string name = t[0];
        if (name.rfind("blocks.", 0) == 0) nblocks = std::max(nblocks, std::stoi(name.substr(7)) + 1);
    }
    bln_.resize(nblocks), b1_.resize(nblocks), b2_.resize(nblocks);
    for (auto& t : j["tensors"]) {
        std::string name = t[0];
        std::vector<int> shape = t[1].get<std::vector<int>>();
        size_t n = 1;
        for (int d : shape) n *= size_t(d);
        auto data = read(n);
        auto lin_w = [&](Lin& L) { L.out = shape[0], L.in = shape[1], L.w = std::move(data); };
        auto ln_of = [&](LN& n, bool w) { (w ? n.w : n.b) = std::move(data); };
        const bool is_w = name.size() > 7 && name.substr(name.size() - 7) == ".weight";
        if (name.rfind("belief.", 0) == 0) {
            continue;  // a training-only output (the belief head)
        } else if (name == "tok.0.weight" || name == "tok.2.weight") {
            lin_w(name[4] == '0' ? tok1_ : tok2_);
        } else if (name == "tok.0.bias" || name == "tok.2.bias") {
            (name[4] == '0' ? tok1_ : tok2_).b = std::move(data);
        } else if (name == "ctx_ev.weight" || name == "ctx_seat.weight") {
            lin_w(name == "ctx_ev.weight" ? ctx_ev_ : ctx_seat_);
            d_ctx_ = shape[0];
        } else if (name == "ctx_ev.bias" || name == "ctx_seat.bias") {
            (name == "ctx_ev.bias" ? ctx_ev_ : ctx_seat_).b = std::move(data);
        } else if (name == "ctx_pos") {
            ctx_pos_ = std::move(data);
        } else if (name == "ctx_norm.weight" || name == "ctx_norm.bias") {
            ln_of(ctx_norm_, is_w);
        } else if (name.rfind("ctx_enc.layers.", 0) == 0) {
            const int k = std::stoi(name.substr(15));
            if (int(enc_.size()) <= k) enc_.resize(k + 1);
            auto& L = enc_[k];
            const std::string part = name.substr(name.find('.', 15) + 1);
            if (part == "self_attn.in_proj_weight") lin_w(L.qkv);
            else if (part == "self_attn.in_proj_bias") L.qkv.b = std::move(data);
            else if (part == "self_attn.out_proj.weight") lin_w(L.out);
            else if (part == "self_attn.out_proj.bias") L.out.b = std::move(data);
            else if (part == "linear1.weight") lin_w(L.l1);
            else if (part == "linear1.bias") L.l1.b = std::move(data);
            else if (part == "linear2.weight") lin_w(L.l2);
            else if (part == "linear2.bias") L.l2.b = std::move(data);
            else if (part == "norm1.weight" || part == "norm1.bias") ln_of(L.n1, is_w);
            else if (part == "norm2.weight" || part == "norm2.bias") ln_of(L.n2, is_w);
            else throw std::runtime_error("unexpected tensor " + name);
        } else if (name.rfind("emb.", 0) == 0) {
            int s = name[4] - '0';
            emb_rows_[s] = shape[0], emb_dim_ = shape[1], emb_[s] = std::move(data);
        } else if (name == "inp.weight") {
            lin_w(inp_);
            hidden_ = shape[0];
        } else if (name == "inp.bias") {
            inp_.b = std::move(data);
        } else if (name == "pi.weight") {
            lin_w(pi_);
        } else if (name == "pi.bias") {
            pi_.b = std::move(data);
        } else if (name == "v.weight") {
            lin_w(v_);
        } else if (name == "v.bias") {
            v_.b = std::move(data);
        } else if (name == "sz_h.weight" || name == "sz_z.weight" || name == "sz_out.1.weight" ||
                   name == "sz_out.3.weight") {
            lin_w(name == "sz_h.weight" ? sz_h_ : name == "sz_z.weight" ? sz_z_ : name == "sz_out.1.weight" ? sz1_ : sz2_);
        } else if (name == "sz_h.bias" || name == "sz_z.bias" || name == "sz_out.1.bias" || name == "sz_out.3.bias") {
            (name == "sz_h.bias" ? sz_h_ : name == "sz_z.bias" ? sz_z_ : name == "sz_out.1.bias" ? sz1_ : sz2_).b =
                std::move(data);
        } else if (name == "norm.weight") {
            norm_.w = std::move(data);
        } else if (name == "norm.bias") {
            norm_.b = std::move(data);
        } else if (name.rfind("blocks.", 0) == 0) {
            int k = std::stoi(name.substr(7));
            size_t dot = name.find('.', 7);
            int part = name[dot + 1] - '0';
            bool w = name.substr(name.rfind('.') + 1) == "weight";
            if (part == 0) (w ? bln_[k].w : bln_[k].b) = std::move(data);
            else if (part == 1) w ? lin_w(b1_[k]) : void(b1_[k].b = std::move(data));
            else if (part == 3) w ? lin_w(b2_[k]) : void(b2_[k].b = std::move(data));
            else throw std::runtime_error("unexpected tensor " + name);
        } else {
            throw std::runtime_error("unexpected tensor " + name);
        }
    }
    if (bf.peek() != EOF) throw std::runtime_error("net.bin is longer than net.json says");
    int nin = info_.size_head ? info_.nbase : info_.nfeat;
    if (info_.arch == "sets") {  // where each other seat's inputs sit (research seat_layout)
        const int P = info_.players, R = P - 1, A = info_.actions, S = A - 3;
        if (tok1_.w.empty() || tok2_.w.empty()) throw std::runtime_error("net.json: arch sets without its seat network");
        int at = P + 4 + 10;
        std::vector<std::vector<int>> cols;
        auto group = [&](int from) {
            std::vector<int> c(R);
            for (int k = 0; k < R; ++k) c[k] = from + k;
            cols.push_back(c);
        };
        for (int k = 0; k < 5; ++k) group(at + k * R);
        at += 5 * R;
        if (info_.feat_stacks || info_.feat_tourney) group(at + 1), at += 1 + R + 1;
        if (info_.feat_tourney) {
            at += P;
            if (info_.feat_bounty > 0) group(at + 1), at += 1 + R;
            group(at + 1), at += 1 + R + 1;
        }
        if (at + A + S != info_.nfeat || info_.feat_seat_angles || info_.history > 0)
            throw std::runtime_error("net.json: arch sets reads a feature layout it does not know");
        tok_idx_.assign(R, std::vector<int>(cols.size()));
        std::vector<uint8_t> in_tok(info_.nfeat, 0);
        for (size_t c = 0; c < cols.size(); ++c)
            for (int k = 0; k < R; ++k) tok_idx_[k][c] = cols[c][k], in_tok[cols[c][k]] = 1;
        glob_idx_.clear();
        for (int q = 0; q < info_.nfeat; ++q)
            if (!in_tok[q]) glob_idx_.push_back(q);
        if (tok1_.in != int(cols.size()) + R) throw std::runtime_error("net.json: the seat network's input size");
        nin = int(glob_idx_.size()) + 2 * tok2_.out;
    } else if (info_.arch == "attn") {
        const int P = info_.players, H = info_.history;
        if (enc_.empty() || ctx_ev_.in != 9 || ctx_seat_.in != 12 || int(ctx_pos_.size()) != (H + P) * d_ctx_ ||
            d_ctx_ % info_.ctx_heads)
            throw std::runtime_error("net.json: arch attn's context network does not match its history inputs");
        nin = info_.nfeat - (H * 9 + P * 12) + 2 * d_ctx_;
    }
    if (inp_.in != nin + 4 * emb_dim_ + 1) throw std::runtime_error("net.json: input size mismatch");
    if (info_.size_head && (sz_h_.w.empty() || sz_z_.w.empty() || sz1_.w.empty() || sz2_.w.empty() || pi_.out != 4))
        throw std::runtime_error("net.json: a size-head network without its size head");
}

namespace {
// y[i][o] = b[o] + w[o] . x[i] for B inputs at once: tiles of 4 weight rows by 4 inputs, each weight and input value
// loaded once per tile and the sums vectorised (omp simd), so the batch runs several times faster than B single
// passes. The sums are taken in a different order from linear(), so results differ from it in the last bits.
// on x86-64 Linux the kernel is built twice, for AVX2 with FMA and for the baseline, and the loader picks the one the
// CPU runs (released binaries target the baseline, so they would otherwise never use the wider registers)
#if defined(__x86_64__) && defined(__linux__) && defined(__GNUC__) && !defined(__clang__)
__attribute__((target_clones("arch=haswell", "default")))
#endif
void linear_batch(const std::vector<float>& w, const std::vector<float>& b, int out, int in, const float* X, float* Y,
                  int B) {
    const int O4 = out / 4 * 4, B4 = B / 4 * 4;
#pragma omp parallel for schedule(static) if (size_t(B) * size_t(out) * size_t(in) > 4000000)
    for (int o = 0; o < O4; o += 4) {
        const float *r0 = w.data() + size_t(o) * in, *r1 = r0 + in, *r2 = r1 + in, *r3 = r2 + in;
        for (int i = 0; i < B4; i += 4) {
            const float *x0 = X + size_t(i) * in, *x1 = x0 + in, *x2 = x1 + in, *x3 = x2 + in;
            float s00 = 0, s01 = 0, s02 = 0, s03 = 0, s10 = 0, s11 = 0, s12 = 0, s13 = 0;
            float s20 = 0, s21 = 0, s22 = 0, s23 = 0, s30 = 0, s31 = 0, s32 = 0, s33 = 0;
#pragma omp simd reduction(+ : s00, s01, s02, s03, s10, s11, s12, s13, s20, s21, s22, s23, s30, s31, s32, s33)
            for (int k = 0; k < in; ++k) {
                const float a0 = x0[k], a1 = x1[k], a2 = x2[k], a3 = x3[k];
                s00 += r0[k] * a0, s01 += r0[k] * a1, s02 += r0[k] * a2, s03 += r0[k] * a3;
                s10 += r1[k] * a0, s11 += r1[k] * a1, s12 += r1[k] * a2, s13 += r1[k] * a3;
                s20 += r2[k] * a0, s21 += r2[k] * a1, s22 += r2[k] * a2, s23 += r2[k] * a3;
                s30 += r3[k] * a0, s31 += r3[k] * a1, s32 += r3[k] * a2, s33 += r3[k] * a3;
            }
            float* y0 = Y + size_t(i) * out + o;
            const size_t st = size_t(out);
            y0[0] = s00 + b[o], y0[1] = s10 + b[o + 1], y0[2] = s20 + b[o + 2], y0[3] = s30 + b[o + 3];
            y0[st] = s01 + b[o], y0[st + 1] = s11 + b[o + 1], y0[st + 2] = s21 + b[o + 2], y0[st + 3] = s31 + b[o + 3];
            y0[2 * st] = s02 + b[o], y0[2 * st + 1] = s12 + b[o + 1], y0[2 * st + 2] = s22 + b[o + 2],
                    y0[2 * st + 3] = s32 + b[o + 3];
            y0[3 * st] = s03 + b[o], y0[3 * st + 1] = s13 + b[o + 1], y0[3 * st + 2] = s23 + b[o + 2],
                    y0[3 * st + 3] = s33 + b[o + 3];
        }
    }
    // the edges: inputs past the last full tile, outputs past the last full tile
    auto one = [&](int o, int i) {
        const float *r = w.data() + size_t(o) * in, *x = X + size_t(i) * in;
        float s = 0;
#pragma omp simd reduction(+ : s)
        for (int k = 0; k < in; ++k) s += r[k] * x[k];
        Y[size_t(i) * out + o] = s + b[o];
    };
    for (int o = 0; o < O4; ++o)
        for (int i = B4; i < B; ++i) one(o, i);
    for (int o = O4; o < out; ++o)
        for (int i = 0; i < B; ++i) one(o, i);
}
}  // namespace

void Net::forward_batch(int B, const float* feat, const int* bk, const int* street, const float* st, float* logits,
                        float* value) const {
    const int nf = info_.nfeat, nin = inp_.in, H = hidden_;
    std::vector<float> X(size_t(B) * nin), h(size_t(B) * H), a(size_t(B) * H), b(size_t(B) * H), xi;
    for (int i = 0; i < B; ++i) {
        float* x = X.data() + size_t(i) * nin;
        trunk_input(feat + size_t(i) * nf, nf, xi);
        std::copy(xi.begin(), xi.end(), x);
        int at = int(xi.size());
        for (int s = 0; s < 4; ++s) {
            int row = std::min(bk[i * 4 + s], emb_rows_[s] - 1);
            float on = street[i] >= s ? 1.0f : 0.0f;
            for (int k = 0; k < emb_dim_; ++k) x[at++] = emb_[s][size_t(row) * emb_dim_ + k] * on;
        }
        x[at] = st[i];
    }
    linear_batch(inp_.w, inp_.b, H, nin, X.data(), h.data(), B);
    for (size_t k = 0; k < b1_.size(); ++k) {
        for (int i = 0; i < B; ++i) layernorm(bln_[k].w, bln_[k].b, h.data() + size_t(i) * H, a.data() + size_t(i) * H, H);
        linear_batch(b1_[k].w, b1_[k].b, H, H, a.data(), b.data(), B);
        for (auto& z : b) z = 0.5f * z * (1.0f + std::erf(z * 0.70710678118654752f));
        linear_batch(b2_[k].w, b2_[k].b, H, H, b.data(), a.data(), B);
        for (size_t q = 0; q < h.size(); ++q) h[q] += a[q];
    }
    for (int i = 0; i < B; ++i) layernorm(norm_.w, norm_.b, h.data() + size_t(i) * H, a.data() + size_t(i) * H, H);
    if (info_.size_head) {
        for (int i = 0; i < B; ++i)
            size_logits(a.data() + size_t(i) * H, feat + size_t(i) * nf, nf, street[i], logits + size_t(i) * info_.actions);
    } else {
        linear_batch(pi_.w, pi_.b, pi_.out, H, a.data(), logits, B);
    }
    if (value) linear_batch(v_.w, v_.b, 1, H, a.data(), value, B);
}

void Net::size_logits(const float* a, const float* feat, int nfeat, int street, float* out) const {
    const int H = hidden_, nb = info_.nbase, S = (nfeat - nb) / 2, D = sz_h_.out;
    std::vector<float> t(4), hh(D), u(D), w(D), g(S);
    linear(pi_.w, pi_.b, 4, H, a, t.data());  // fold, call, raise, all-in
    linear(sz_h_.w, sz_h_.b, D, H, a, hh.data());
    auto gelu = [](float z) { return 0.5f * z * (1.0f + std::erf(z * 0.70710678118654752f)); };
    bool anyl = false;
    for (int k = 0; k < S; ++k) {
        const bool legal = feat[nb + S + k] > 0.5f;
        if (!legal) {
            g[k] = -1e9f;
            continue;
        }
        anyl = true;
        const float x = feat[nb + k] * 10.0f;
        const float z[3] = {x, std::log(x + 0.01f), street == 0 ? 1.0f : 0.0f};
        linear(sz_z_.w, sz_z_.b, D, 3, z, u.data());
        for (int q = 0; q < D; ++q) u[q] = gelu(u[q] + hh[q]);
        linear(sz1_.w, sz1_.b, D, D, u.data(), w.data());
        for (auto& q : w) q = gelu(q);
        linear(sz2_.w, sz2_.b, 1, D, w.data(), &g[k]);
    }
    float mx = -1e30f;
    for (float x : g) mx = std::max(mx, x);
    double se = 0;
    for (float x : g) se += std::exp(double(x - mx));
    const float lse = mx + float(std::log(se));
    out[0] = t[0], out[1] = t[1], out[S + 2] = t[3];
    for (int k = 0; k < S; ++k) out[2 + k] = t[2] + (anyl ? g[k] - lse : -1e9f);
}

void Net::seat_set(const float* feat, std::vector<float>& x) const {
    const int R = int(tok_idx_.size()), d = int(tok_idx_[0].size()), T = tok2_.out;
    std::vector<float> in(d + R), u(tok1_.out), t(T), sum(T, 0.0f), mx(T, -INFINITY);
    auto gelu = [](float z) { return 0.5f * z * (1.0f + std::erf(z * 0.70710678118654752f)); };
    for (int k = 0; k < R; ++k) {
        for (int c = 0; c < d; ++c) in[c] = feat[tok_idx_[k][c]];
        for (int q = 0; q < R; ++q) in[d + q] = q == k;  // the seat's position relative to me
        linear(tok1_.w, tok1_.b, tok1_.out, tok1_.in, in.data(), u.data());
        for (auto& z : u) z = gelu(z);
        linear(tok2_.w, tok2_.b, T, tok2_.in, u.data(), t.data());
        for (int q = 0; q < T; ++q) t[q] = gelu(t[q]), sum[q] += t[q], mx[q] = std::max(mx[q], t[q]);
    }
    x.clear();
    for (int q : glob_idx_) x.push_back(feat[q]);
    x.insert(x.end(), sum.begin(), sum.end());
    x.insert(x.end(), mx.begin(), mx.end());
}

void Net::context(const float* feat, int nfeat, std::vector<float>& x) const {
    const int H = info_.history, P = info_.players, D = d_ctx_, N = H + P, A = info_.actions;
    const int cut = nfeat - A - (A - 3), w = H * 9 + P * 12, from = cut - w;
    const int nh = info_.ctx_heads, hd = D / nh;
    std::vector<float> y(size_t(N) * D), a(D), qkv(size_t(N) * 3 * D), o(D), z(D), f1(enc_.empty() ? 0 : enc_[0].l1.out);
    std::vector<uint8_t> valid(N);
    for (int t = 0; t < N; ++t) {
        const bool ev = t < H;
        const float* in = feat + from + (ev ? t * 9 : H * 9 + (t - H) * 12);
        valid[t] = in[0] > 0.5f;
        const Lin& L = ev ? ctx_ev_ : ctx_seat_;
        linear(L.w, L.b, D, L.in, in, y.data() + size_t(t) * D);
        for (int q = 0; q < D; ++q) y[size_t(t) * D + q] += ctx_pos_[size_t(t) * D + q];
    }
    const float scale = 1.0f / std::sqrt(float(hd));
    std::vector<float> sc(N);
    for (auto& L : enc_) {
        for (int t = 0; t < N; ++t) {  // q, k, v of every token, from its pre-norm
            layernorm(L.n1.w, L.n1.b, y.data() + size_t(t) * D, a.data(), D);
            linear(L.qkv.w, L.qkv.b, 3 * D, D, a.data(), qkv.data() + size_t(t) * 3 * D);
        }
        std::vector<float> att(size_t(N) * D);
        for (int t = 0; t < N; ++t) {
            for (int h = 0; h < nh; ++h) {
                const float* q = qkv.data() + size_t(t) * 3 * D + h * hd;
                float mx = -INFINITY;
                for (int u = 0; u < N; ++u) {
                    if (!valid[u]) {
                        sc[u] = -INFINITY;
                        continue;
                    }
                    const float* k = qkv.data() + size_t(u) * 3 * D + D + h * hd;
                    float s = 0;
                    for (int e = 0; e < hd; ++e) s += q[e] * k[e];
                    sc[u] = s * scale, mx = std::max(mx, sc[u]);
                }
                double zs = 0;
                for (int u = 0; u < N; ++u) zs += sc[u] = valid[u] ? std::exp(sc[u] - mx) : 0.0f;
                float* out = att.data() + size_t(t) * D + h * hd;
                for (int u = 0; u < N; ++u) {
                    if (!valid[u]) continue;
                    const float p = float(sc[u] / zs);
                    const float* v = qkv.data() + size_t(u) * 3 * D + 2 * D + h * hd;
                    for (int e = 0; e < hd; ++e) out[e] += p * v[e];
                }
            }
        }
        for (int t = 0; t < N; ++t) {
            float* yt = y.data() + size_t(t) * D;
            linear(L.out.w, L.out.b, D, D, att.data() + size_t(t) * D, o.data());
            for (int q = 0; q < D; ++q) yt[q] += o[q];
            layernorm(L.n2.w, L.n2.b, yt, a.data(), D);
            linear(L.l1.w, L.l1.b, L.l1.out, D, a.data(), f1.data());
            for (auto& v : f1) v = std::max(v, 0.0f);
            linear(L.l2.w, L.l2.b, D, L.l2.in, f1.data(), z.data());
            for (int q = 0; q < D; ++q) yt[q] += z[q];
        }
    }
    std::vector<float> mean(D, 0.0f), me(D);
    int nv = 0;
    for (int t = 0; t < N; ++t) {
        layernorm(ctx_norm_.w, ctx_norm_.b, y.data() + size_t(t) * D, a.data(), D);
        if (valid[t]) {
            ++nv;
            for (int q = 0; q < D; ++q) mean[q] += a[q];
        }
        if (t == N - 1) me = a;  // my own seat's token (the last)
    }
    for (auto& v : mean) v /= float(std::max(nv, 1));
    x.assign(feat, feat + from);
    x.insert(x.end(), mean.begin(), mean.end());
    x.insert(x.end(), me.begin(), me.end());
    x.insert(x.end(), feat + cut, feat + nfeat);
}

void Net::trunk_input(const float* feat, int nfeat, std::vector<float>& x) const {
    if (info_.arch == "sets") return seat_set(feat, x);
    if (info_.arch == "attn") return context(feat, nfeat, x);
    x.assign(feat, feat + (info_.size_head ? info_.nbase : nfeat));
}

void Net::forward(const std::vector<float>& feat, const std::array<int, 4>& bk, int street, float st,
                  std::vector<float>& logits, float& value, std::vector<float>* hidden) const {
    std::vector<float> x;
    trunk_input(feat.data(), int(feat.size()), x);
    for (int s = 0; s < 4; ++s) {
        int row = std::min(bk[s], emb_rows_[s] - 1);
        float on = street >= s ? 1.0f : 0.0f;
        for (int k = 0; k < emb_dim_; ++k) x.push_back(emb_[s][size_t(row) * emb_dim_ + k] * on);
    }
    x.push_back(st);
    const int H = hidden_;
    std::vector<float> h(H), a(H), b(H);
    linear(inp_.w, inp_.b, H, inp_.in, x.data(), h.data());
    for (size_t k = 0; k < b1_.size(); ++k) {
        layernorm(bln_[k].w, bln_[k].b, h.data(), a.data(), H);
        linear(b1_[k].w, b1_[k].b, H, H, a.data(), b.data());
        for (auto& z : b) z = 0.5f * z * (1.0f + std::erf(z * 0.70710678118654752f));
        linear(b2_[k].w, b2_[k].b, H, H, b.data(), a.data());
        for (int q = 0; q < H; ++q) h[q] += a[q];
    }
    layernorm(norm_.w, norm_.b, h.data(), a.data(), H);
    if (info_.size_head) {
        logits.assign(info_.actions, 0.0f);
        size_logits(a.data(), feat.data(), int(feat.size()), street, logits.data());
    } else {
        logits.assign(pi_.out, 0.0f);
        linear(pi_.w, pi_.b, pi_.out, H, a.data(), logits.data());
    }
    linear(v_.w, v_.b, 1, H, a.data(), &value);
    if (hidden) hidden->assign(a.begin(), a.begin() + H);
}

std::vector<float> embed_hidden(const std::vector<float>& h) {
    const int n = int(h.size());
    // the projection matrix, generated once per input size from a fixed seed (splitmix64 + Box-Muller): portable,
    // unlike std::normal_distribution, whose numbers differ between standard libraries
    static std::mutex mu;
    static std::map<int, std::vector<float>> mats;
    const std::vector<float>* M;
    {
        std::lock_guard<std::mutex> lk(mu);
        auto& m = mats[n];
        if (m.empty()) {
            uint64_t x = 0x6b657374726c3132ULL;
            auto next = [&x] {
                uint64_t z = (x += 0x9e3779b97f4a7c15ULL);
                z = (z ^ (z >> 30)) * 0xbf58476d1ce4e5b9ULL;
                z = (z ^ (z >> 27)) * 0x94d049bb133111ebULL;
                return double((z ^ (z >> 31)) >> 11) * (1.0 / 9007199254740992.0);
            };
            m.resize(size_t(kEmbedDim) * n);
            for (size_t k = 0; k < m.size(); k += 2) {
                double u1 = std::max(next(), 1e-300), u2 = next(), r = std::sqrt(-2.0 * std::log(u1));
                m[k] = float(r * std::cos(6.283185307179586 * u2));
                if (k + 1 < m.size()) m[k + 1] = float(r * std::sin(6.283185307179586 * u2));
            }
        }
        M = &m;
    }
    std::vector<float> e(kEmbedDim, 0.0f);
    double norm = 0;
    for (int o = 0; o < kEmbedDim; ++o) {
        double s = 0;
        const float* r = M->data() + size_t(o) * n;
        for (int k = 0; k < n; ++k) s += double(r[k]) * h[k];
        e[o] = float(s), norm += s * s;
    }
    norm = std::sqrt(norm);
    if (norm > 0)
        for (auto& v : e) v = float(v / norm);
    return e;
}

float cosine(const float* a, const float* b, int n) {
    double ab = 0, aa = 0, bb = 0;
    for (int k = 0; k < n; ++k) ab += double(a[k]) * b[k], aa += double(a[k]) * a[k], bb += double(b[k]) * b[k];
    return aa > 0 && bb > 0 ? float(ab / std::sqrt(aa * bb)) : 0.0f;
}

std::vector<float> Net::policy(const std::vector<float>& logits, const std::vector<uint8_t>& legal) const {
    std::vector<float> p(logits.size(), 0.0f);
    float mx = -INFINITY;
    for (size_t k = 0; k < logits.size(); ++k)
        if (legal[k]) mx = std::max(mx, logits[k]);
    double z = 0;
    for (size_t k = 0; k < logits.size(); ++k)
        if (legal[k]) z += p[k] = std::exp(logits[k] - mx);
    for (auto& q : p) q = float(q / z);
    return p;
}

std::vector<double> start_equity(const std::vector<double>& stacks, const TourneyCtx& ctx) {
    auto eq = icm(stacks, ctx.pay);
    double total = 0;
    for (double x : stacks) total += x;
    double pool = 0;  // every bounty, shared by chips (ninemax_selfplay.start_equity): the equities keep the money whole
    for (double b : ctx.bounty) pool += b;
    for (size_t j = 0; j < eq.size() && !ctx.bounty.empty(); ++j) eq[j] += pool * stacks[j] / std::max(total, 1.0);
    return eq;
}

std::vector<double> end_equity(const std::vector<double>& stacks, const std::vector<double>& payoff, const TourneyCtx& ctx,
                               const std::vector<int64_t>& contrib, const std::vector<uint8_t>& folded,
                               const std::vector<int>& ranks) {
    const auto end = end_stacks(stacks, payoff);
    auto eq = icm(end, ctx.pay);
    if (ctx.bounty.empty()) return eq;
    const size_t P = stacks.size();
    auto bty = [&](size_t j) { return j < ctx.bounty.size() ? ctx.bounty[j] : 0.0; };
    std::vector<double> left(P), alive(P), k(P, 0.0);
    std::vector<uint8_t> busted(P, 0);
    double pool = 0, chips = 0;
    for (size_t j = 0; j < P; ++j) busted[j] = stacks[j] > 0 && stacks[j] + payoff[j] <= 0.5;
    // knockouts (ninemax_selfplay.knockouts): a busted player's bounty, half in cash, to the best live hand(s) among
    // the players who put in at least as much as it did, split between ties (the pot that took its last chips)
    for (size_t i = 0; i < P; ++i) {
        if (!busted[i]) continue;
        int best = std::numeric_limits<int>::max(), n = 0;
        for (size_t j = 0; j < P; ++j)
            if (!folded[j] && contrib[j] >= contrib[i]) best = std::min(best, ranks[j]);
        for (size_t j = 0; j < P; ++j) n += !folded[j] && contrib[j] >= contrib[i] && ranks[j] == best;
        for (size_t j = 0; j < P; ++j)
            if (!folded[j] && contrib[j] >= contrib[i] && ranks[j] == best) k[j] += bty(i) / std::max(n, 1) / 2;
    }
    for (size_t j = 0; j < P; ++j) {
        left[j] = (busted[j] ? 0.0 : bty(j)) + k[j];
        alive[j] = busted[j] ? 0.0 : end[j];
        eq[j] += k[j];
    }
    for (size_t j = 0; j < P; ++j) pool += left[j], chips += alive[j];
    for (size_t j = 0; j < P; ++j) eq[j] += pool * alive[j] / std::max(chips, 1.0);
    return eq;
}

}
