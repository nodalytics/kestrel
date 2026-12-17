// The C++ side of the Rust port's comparison: research's 9-max vectors replayed through the core as the self-test
// does, every computed value written to a JSON file in the order the Rust core_check writes them
// (tools/compare_core_dumps.py compares the two), and with --bench N the forward pass timed over the vectors' spots.
//   kestrel_core_dump --vectors vectors_nm51.json --model DIR [--mined FILE] --dump OUT.json [--bench N]
#include <array>
#include <chrono>
#include <cstdio>
#include <fstream>
#include <string>
#include <tuple>
#include <vector>

#include <nlohmann/json.hpp>

#include "kestrel/icm.hpp"
#include "kestrel/net.hpp"
#include "kestrel/play_rules.hpp"
#include "kestrel/table.hpp"

using namespace kestrel;
using nlohmann::json;

int main(int argc, char** argv) {
    std::string vfile, model, mined_path, out;
    int bench = 0;
    for (int k = 1; k + 1 < argc; k += 2) {
        const std::string a = argv[k], v = argv[k + 1];
        if (a == "--vectors") vfile = v;
        else if (a == "--model") model = v;
        else if (a == "--mined") mined_path = v;
        else if (a == "--dump") out = v;
        else if (a == "--bench") bench = std::stoi(v);
    }
    if (vfile.empty() || model.empty() || out.empty()) {
        std::fprintf(stderr, "usage: kestrel_core_dump --vectors FILE --model DIR [--mined FILE] --dump OUT [--bench N]\n");
        return 2;
    }
    std::ifstream vf(vfile);
    const json V = json::parse(vf);
    const Net net(model);
    const NetInfo& info = net.info();
    std::vector<MinedRule> mined = info.mined;
    if (!mined_path.empty()) {
        std::ifstream mf(mined_path);
        mined = parse_mined_rules(json::parse(mf).at("rules").dump());
    }
    const Menu menu = Menu::named(info.menu);
    json d = {{"actor", json::array()}, {"legal", json::array()}, {"targets", json::array()}, {"feat", json::array()},
              {"strength", json::array()}, {"logits", json::array()}, {"value", json::array()}, {"rules", json::array()},
              {"eq0", json::array()}, {"payoffs", json::array()}, {"icm", json::array()}};
    std::vector<std::tuple<std::vector<float>, std::array<int, 4>, int, float>> spots;
    for (auto& H : V["hands"]) {
        const auto stacks = H["stacks"].get<std::vector<int64_t>>();
        Table T(stacks, menu, info.rules);
        std::vector<int> cd;
        if (H.contains("cards")) {
            cd = H["cards"].get<std::vector<int>>();
            const size_t at = 2 * stacks.size();
            if (cd.size() >= at + 5) T.board.assign(cd.begin() + at, cd.begin() + at + 5);
        }
        TourneyCtx ctx;
        if (!H["pay"].is_null()) {
            ctx.pay = H["pay"].get<std::vector<double>>();
            if (H.contains("bounty") && !H["bounty"].is_null()) ctx.bounty = H["bounty"].get<std::vector<double>>();
            ctx.eq0 = start_equity(std::vector<double>(stacks.begin(), stacks.end()), ctx);
            for (size_t j = 0; j < H["eq0"].size(); ++j) d["eq0"].push_back(ctx.eq0[j]);
        }
        const auto bks = H["buckets"].get<std::vector<std::vector<int>>>();
        for (auto& St : H["steps"]) {
            d["actor"].push_back(T.actor());
            if (T.actor() != St["actor"].get<int>()) break;
            std::vector<float> t;
            const auto L = T.legal(&t);
            for (auto x : L) d["legal"].push_back(int(x));
            for (auto x : t) d["targets"].push_back(double(x));
            const auto f = features(T, info, ctx.pay.empty() ? nullptr : &ctx);
            for (auto x : f) d["feat"].push_back(double(x));
            const int i = T.actor();
            const std::array<int, 4> bk{bks[i][0], bks[i][1], bks[i][2], bks[i][3]};
            d["strength"].push_back(double(strength(info, T.street(), bk[T.street()])));
            const auto wf = St["feat"].get<std::vector<double>>();
            const std::vector<float> rf(wf.begin(), wf.end());
            std::vector<float> lg;
            float v;
            const float st = float(St["strength"].get<double>());
            net.forward(rf, bk, T.street(), st, lg, v);
            for (auto x : lg) d["logits"].push_back(double(x));
            d["value"].push_back(double(v));
            spots.emplace_back(rf, bk, T.street(), st);
            if (St.contains("rules") && !cd.empty()) {
                auto p = net.policy(lg, L);
                apply_play_rules(T, i, cd[2 * i], cd[2 * i + 1], p, info.pro_rules);
                apply_mined_rules(T, i, cd[2 * i], cd[2 * i + 1], St["strength"].get<double>(), mined, p);
                for (auto x : p) d["rules"].push_back(double(x));
            }
            T.step(St["action"].get<int>());
        }
        for (double x : T.payoffs(H["ranks"].get<std::vector<int>>())) d["payoffs"].push_back(x);
    }
    for (auto& C : V["icm"])
        for (double x : icm(C["stacks"].get<std::vector<double>>(), C["pay"].get<std::vector<double>>())) d["icm"].push_back(x);
    std::ofstream(out) << d.dump();
    std::printf("kestrel core (C++): %zu 9-max hands, %zu spots written to %s\n", V["hands"].size(), spots.size(), out.c_str());
    if (bench > 0) {
        std::vector<float> lg;
        float v, sink = 0;
        const auto t0 = std::chrono::steady_clock::now();
        for (int r = 0; r < bench; ++r)
            for (auto& [f, bk, s, st] : spots) net.forward(f, bk, s, st, lg, v), sink += v + lg[0];
        const double us = std::chrono::duration<double, std::micro>(std::chrono::steady_clock::now() - t0).count() /
                          double(size_t(bench) * spots.size());
        std::printf("bench: forward %.2f us a spot (%zu spots x %d; checksum %.3f)\n", us, spots.size(), bench, sink);
    }
    return 0;
}
