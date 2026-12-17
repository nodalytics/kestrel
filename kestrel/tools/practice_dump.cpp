// Practice tournaments for comparing the Rust port with the C++ (kestrel/rust/src/bin/practice_check.rs plays the same):
//   kestrel_practice_dump --models DIR --pack DIR --dump OUT.json [--hands N]
// Every event each tournament emits and every question it asks a human seat, in order, then its standings. The human
// answers by a fixed rule, now and then with a slot that is not legal, and once stops the session mid-hand.
#include <cstdio>
#include <fstream>
#include <map>
#include <memory>
#include <string>
#include <vector>

#include <nlohmann/json.hpp>

#include "kestrel/buckets.hpp"
#include "kestrel/practice.hpp"

using namespace kestrel;
using json = nlohmann::json;

int main(int argc, char** argv) {
    std::map<std::string, std::string> arg;
    for (int k = 1; k + 1 < argc; k += 2) arg[argv[k]] = argv[k + 1];
    if (!arg.count("--models") || !arg.count("--pack") || !arg.count("--dump")) {
        std::fprintf(stderr, "usage: kestrel_practice_dump --models DIR --pack DIR --dump OUT.json [--hands N]\n");
        return 2;
    }
    const int max_hands = arg.count("--hands") ? std::stoi(arg["--hands"]) : 150;
    buckets_init(arg["--pack"]);
    std::map<std::string, std::unique_ptr<Net>> nets;
    for (const char* m : {"nm51", "nm51-pro", "nm46", "nm30"}) nets[m] = std::make_unique<Net>(arg["--models"] + "/" + m);
    json out = json::object();
    auto run = [&](const std::string& name, PracticeTournament& t) {
        json ev = json::array();
        int asked = 0;
        auto emit = [&](const json& e) { ev.push_back(e); };
        auto ask = [&](const json& q) {
            ev.push_back(q);
            ++asked;
            const auto& c = q["choices"];
            if (asked == 7) return -1;                  // the user stops the session
            if (asked % 11 == 0) return 99;             // a slot that does not exist
            if (asked % 13 == 0) return 0 == c[0]["slot"].get<int>() ? 0 : 1;
            return c[size_t(asked * 7 + q["street"].get<int>()) % c.size()]["slot"].get<int>();
        };
        for (int h = 0; h < max_hands && !t.over(); ++h) t.play_hand(emit, ask);
        out[name] = {{"events", ev}, {"standings", t.standings()}, {"hands", t.hands()}, {"over", t.over()}};
    };
    {
        PracticeConfig c;
        c.seed = 3;
        PracticeTournament t(*nets["nm51"], c, "nm51");
        run("solo", t);
    }
    {
        PracticeConfig c;
        c.seed = 5, c.players = 6, c.human = true, c.human_name = "Ada";
        PracticeTournament t(*nets["nm51-pro"], c, "nm51-pro");
        run("human", t);
    }
    {
        PracticeConfig c;
        c.seed = 9, c.players = 8, c.avg_bb = 14, c.hands_per_level = 6;
        std::vector<PracticeSeat> lineup{{"nm51", nets["nm51"].get()}, {"nm51-pro", nets["nm51-pro"].get()},
                                         {"You", nullptr}, {"nm46", nets["nm46"].get()}};
        PracticeTournament t(lineup, c);
        run("lineup", t);
    }
    {
        PracticeConfig c;
        c.seed = 11, c.players = 7, c.avg_bb = 12, c.bounty = 0.5, c.spread = 0.9;
        PracticeTournament t(*nets["nm30"], c, "nm30");
        run("bounty", t);
    }
    {
        PracticeConfig c;
        c.seed = 13, c.players = 2, c.avg_bb = 25;
        PracticeTournament t(*nets["nm51"], c, "nm51");
        run("headsup", t);
    }
    json mm = json::array();
    for (auto& [a, na] : nets)
        for (auto& [b, nb] : nets) mm.push_back({a, b, practice_mismatch(na->info(), nb->info())});
    out["mismatch"] = mm;
    out["positions"] = json::array();
    for (int n = 2; n <= 9; ++n) out["positions"].push_back(position_names(n));
    std::ofstream(arg["--dump"]) << out.dump(1) << "\n";
    std::printf("done\n");
    return 0;
}
