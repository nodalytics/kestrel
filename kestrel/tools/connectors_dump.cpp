// The C++ side of the Rust port's connector checks (kestrel/rust/src/bin/connectors_check.rs): the collusion read,
// opponent profiles and book, and the database, on hands tools/connectors_fixtures.py made.
//   kestrel_connectors_dump --plan HANDS.json --dir EMPTY_DIR --dump OUT.json
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <map>
#include <set>
#include <string>
#include <vector>

#include <nlohmann/json.hpp>

#include "kestrel/behaviour.hpp"
#include "kestrel/opponents.hpp"
#include "kestrel/profile.hpp"
#include "kestrel/store.hpp"

using namespace kestrel;
using json = nlohmann::json;

int main(int argc, char** argv) {
    std::string plan, dir, out;
    for (int i = 1; i + 1 < argc; i += 2) {
        const std::string k = argv[i];
        if (k == "--plan") plan = argv[i + 1];
        else if (k == "--dir") dir = argv[i + 1];
        else if (k == "--dump") out = argv[i + 1];
    }
    if (plan.empty() || dir.empty() || out.empty()) {
        std::fprintf(stderr, "usage: kestrel_connectors_dump --plan HANDS.json --dir EMPTY_DIR --dump OUT.json\n");
        return 2;
    }
    std::ifstream pf(plan);
    const json hands = json::parse(pf)["hands"];
    json o;
    const std::vector<std::string> plats = {"testplatform", "slumbot", "openpoker", "nowhere"};

    // the collusion read: every table, and one platform's
    std::vector<json> tables, tp;
    for (auto& h : hands) {
        tables.push_back(h["table"]);
        if (h["platform"] == "testplatform") tp.push_back(h["table"]);
    }
    o["soft_play"] = to_json(soft_play(tables, "kestrel"));
    o["soft_play_tp"] = to_json(soft_play(tp, "kestrel"), 0.2);
    o["soft_play_none"] = to_json(soft_play({}, "kestrel"));

    // the opponent book, saved into the database too
    Store store(dir + "/k.db");
    {
        OpponentBook book(dir + "/book.json");
        book.set_store(&store);
        json snaps = json::array();
        std::set<std::string> names;
        for (size_t i = 0; i < hands.size(); ++i) {
            auto& h = hands[i];
            std::vector<SeenAction> acts;
            for (auto& a : h["acts"]) acts.push_back({a["player"], a["street"], a["kind"]});
            std::map<std::string, std::vector<std::string>> shown;
            for (auto& [k, v] : h["shown"].items()) shown[k] = v.get<std::vector<std::string>>();
            const auto players = h["players"].get<std::vector<std::string>>();
            for (auto& p : players) names.insert(p);
            book.record(h["platform"], players, acts, shown, h["board"].get<std::vector<std::string>>(), "kestrel");
            if (i % 400 == 399) snaps.push_back(book.platform("testplatform"));
        }
        names.insert("nobody");
        o["book_snaps"] = snaps;
        o["platforms"] = book.platforms();
        for (auto& p : plats) {
            o["platform"][p] = book.platform(p);
            for (auto& n : names) {
                const json pj = book.player(p, n);
                o["player"][p][n] = pj;
                o["hud"][p][n] = book.hud(p, n);
                o["similar"][p][n] = book.similar(p, n);
                o["similar_all"][p][n] = book.similar(p, n, 3, true, 10);
                const OpponentTilt t = opponent_tilt(pj);
                o["tilt"][p][n] = {t.fold, t.call, t.raise};
            }
        }
        book.flush();
    }
    {
        OpponentBook again(dir + "/book.json");  // read back from the file
        for (auto& p : plats) o["reread"][p] = again.platform(p);
    }
    json types = json::array();
    for (auto& t : player_types()) types.push_back({{"name", t.name}, {"about", t.about}, {"vector", profile_vector(t.rates)}});
    o["types"] = types;

    // the database
    std::map<std::string, int64_t> sid;
    std::vector<int64_t> first_spots;
    for (auto& h : hands) {
        const std::string p = h["platform"];
        if (!sid.count(p)) sid[p] = store.begin_session("session", p, "nm51", "search", dir + "/out-" + p);
        const int64_t hid = store.add_hand(sid[p], h["record"]);
        std::vector<Store::Spot> spots;
        for (auto& s : h["spots"]) {
            Store::Spot sp;
            sp.street = s["street"], sp.pos = s["pos"], sp.chose = s["chose"];
            for (auto& x : s["vec"]) sp.vec.push_back(float(x.get<double>()));
            spots.push_back(sp);
        }
        store.add_spots(hid, "nm51", spots);
    }
    o["resume_same_id"] = store.begin_session("session", "testplatform", "x", "y", dir + "/out-testplatform") == sid["testplatform"];
    o["session_no_dir"] = store.begin_session("practice", "practice", "nm51", "", "");
    store.end_session(sid["slumbot"], {{"hands", 1}, {"note", "done"}});
    o["stats"] = store.stats();
    o["sessions"] = store.sessions();
    o["sessions_page"] = store.sessions(2, 1);
    o["hands_all"] = store.hands(0, "", 50, 0);
    o["hands_session"] = store.hands(sid["testplatform"], "", 10, 5);
    o["hands_slumbot"] = store.hands(0, "slumbot", 20, 0);
    std::string me;
    o["tables_all"] = store.tables("", &me);
    o["tables_me"] = me;
    o["tables_openpoker"] = store.tables("openpoker");
    json sim = json::array();
    for (int64_t id : {int64_t(1), int64_t(5), int64_t(40), int64_t(99999)}) {
        std::string model;
        const auto v = store.spot_vec(id, &model);
        sim.push_back({{"id", id}, {"model", model}, {"vec", v}, {"similar", store.similar("nm51", v, 10, id)},
                       {"similar3", store.similar("nm51", v, 3)}, {"other_model", store.similar("nm30", v)}});
    }
    o["spots"] = sim;
    // a session folder from before the database
    const std::string imp = dir + "/imp-practice-1";
    std::filesystem::create_directories(imp);
    {
        std::ofstream f(imp + "/hands.jsonl");
        for (size_t i = 0; i < 25 && i < hands.size(); ++i) {
            json r = hands[i]["record"];
            if (i % 3 == 0) r.erase("connector");
            f << r.dump() << "\n";
            if (i == 7) f << "not json\n";
        }
        std::ofstream s(imp + "/summary.json");
        s << json{{"hands", 25}}.dump();
    }
    o["import"] = store.import_dir(imp);
    o["import_again"] = store.import_dir(imp);
    o["import_missing"] = store.import_dir(dir + "/none");
    o["stats_after"] = store.stats();
    o["sessions_after"] = store.sessions(3, 0);
    std::ofstream(out) << o.dump();
    return 0;
}
