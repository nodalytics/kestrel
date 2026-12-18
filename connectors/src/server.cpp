#include "kestrel/server.hpp"

#include <atomic>
#include <chrono>
#include <condition_variable>
#include <csignal>
#include <deque>
#include <filesystem>
#include <algorithm>
#include <cstdlib>
#include <fstream>
#include <cmath>
#include <map>
#include <random>
#include <memory>
#include <mutex>
#include <thread>

#include <httplib.h>
#ifndef _WIN32
#include <arpa/inet.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>
#include <ifaddrs.h>
#include <netinet/in.h>
#endif
#ifdef _WIN32
#include <aclapi.h>
#include <sddl.h>
#endif

#include "kestrel/connector.hpp"
#include "kestrel/codec_acpc.hpp"
#include "kestrel/gateway.hpp"
#include "kestrel/headsup.hpp"
#include "kestrel/buckets.hpp"
#include "kestrel/luck.hpp"
#include "kestrel/net.hpp"
#include "kestrel/icm.hpp"
#include "kestrel/store.hpp"
#include "kestrel/opponents.hpp"
#include "kestrel/ninemax_spot.hpp"
#include "kestrel/practice.hpp"
#include "kestrel/models.hpp"
#include "kestrel/behaviour.hpp"
#include "kestrel/session.hpp"

namespace kestrel {

namespace {

constexpr const char* VERSION = "0.5.9";

// the models and solvers a table can play with; heads-up connectors take the heads-up blueprint
TexasSolverConfig ts_config(const ServeOptions& o) {
    TexasSolverConfig c;
    c.bin = o.ts_bin, c.resources = o.ts_resources, c.threads = o.ts_threads;
    return c;
}

json solvers_json(const ServeOptions& o) {
    std::string why;
    bool ts = ts_config(o).usable(&why);
    return json::array({{{"name", "none"}, {"about", "the model's own policy"}, {"available", true}},
                        {{"name", "kestrel-river"}, {"about", "safe river re-solve (CFR+ with the gadget), heads-up"},
                         {"available", true}},
                        {{"name", "texassolver"},
                         {"about", std::string(ts ? "TexasSolver on the turn and river from the blueprint's ranges, heads-up"
                                                  : "TexasSolver: " + why) +
                                       ". UNSAFE re-solve, for study only: no safety gadget, so an opponent who deviates "
                                       "exploits it (LBR's edge measured +996, against +105 for kestrel-river); keep it "
                                       "off for play"},
                         {"unsafe", true},
                         {"available", ts}},
                        {{"name", "search"},
                         {"about", "9-max: search at decision time, " + std::to_string(o.search_samples) +
                                       " deals each, opponents' ranges from their actions. For strong, balanced opponents: +4 to +6 bb/100 over "
                                       "the network against nm25-like play, but it assumes everyone plays like the network and lost "
                                       "-96 bb/100 to calling stations in tests (search-exploit or search-robust there)"},
                         {"available", true}, {"players", 9}},
                        {{"name", "search-robust"},
                         {"about", "9-max: search that assumes the opponents may play tighter, looser or more aggressive "
                                   "(after Pluribus); never below the network in tests, about 3x slower than search"},
                         {"available", true}, {"players", 9}},
                        {{"name", "search-exploit"},
                         {"about", "9-max: search that also plays each opponent as its profile says (fold, call and "
                                   "raise tendencies from its statistics), weighted by the evidence: safe exploitation"},
                         {"available", true}, {"players", 9}}});
}

// 9-max solvers: none, search, search-robust or search-exploit; false for anything else
bool nine_max_solver(const std::string& s) {
    return s == "none" || s == "search" || s == "search-robust" || s == "search-exploit";
}

struct Engines {
    std::mutex mu;
    std::map<std::string, std::shared_ptr<HUBlueprint>> by_key;
    std::shared_ptr<HUBlueprint> get(const ServeOptions& o, const std::string& model, const std::string& solver) {
        std::lock_guard<std::mutex> lk(mu);
        auto& e = by_key[model + "+" + solver];
        if (!e) {
            e = std::make_shared<HUBlueprint>(o.pack);
            if (o.salt) e->set_salt(*o.salt);
            if (solver == "kestrel-river") e->set_resolve(o.resolve_iters), e->set_resolve_floor(o.resolve_floor);
            if (solver == "texassolver") e->set_texassolver(ts_config(o));
        }
        return e;
    }
    std::map<std::string, std::shared_ptr<Net>> nets;
    std::shared_ptr<Net> net(const std::string& dir) {
        std::lock_guard<std::mutex> lk(mu);
        auto& n = nets[dir];
        if (!n) n = std::make_shared<Net>(dir);
        return n;
    }
};

// the 9-max tournament networks: installed packages (verified) and plain model folders with net.json
std::vector<std::pair<std::string, std::string>> nine_max_models(const ServeOptions& o) {
    std::vector<std::pair<std::string, std::string>> out;
    for (auto& m : list_models(o.models.empty() ? default_models_dir() : o.models))
        if (m.verified && m.players == 9 && std::filesystem::exists(std::filesystem::path(m.dir) / "net.json"))
            out.push_back({m.name, m.dir});
    std::vector<std::string> dirs = o.extra_models;
    if (!o.models.empty()) dirs.insert(dirs.begin(), o.models);
    for (auto& dir : dirs) {
        std::error_code ec;
        for (auto& d : std::filesystem::directory_iterator(dir, ec)) {
            if (!std::filesystem::exists(d.path() / "net.json")) continue;
            if (std::filesystem::exists(d.path() / "model.json") && !verify_model(d.path().string()).verified) continue;
            std::string n = d.path().filename().string();
            if (std::none_of(out.begin(), out.end(), [&](auto& x) { return x.first == n; }))
                out.push_back({n, d.path().string()});
        }
    }
    // the default first (new tables, practice and advice take the first), the others by name
    std::sort(out.begin(), out.end(), [&](auto& a, auto& b) {
        bool da = a.first == o.nine_max_default, db = b.first == o.nine_max_default;
        return da != db ? da : a.first < b.first;
    });
    return out;
}

json models_json(const ServeOptions& o) {
    json a = json::array();
    bool pack = std::filesystem::exists(std::filesystem::path(o.pack) / "tree.tsv");
    a.push_back({{"name", "hu-blueprint"}, {"game", "heads-up"}, {"players", 2}, {"available", pack},
                 {"practice", false},
                 {"about", pack ? "heads-up blueprint, 200bb (the data pack)"
                                : "heads-up blueprint: the data pack is not installed (" + o.pack + ")"}});
    for (auto& [name, dir] : nine_max_models(o)) {
        // the game it was trained for, from its net.json: tournament (ICM), bounty tournament (PKO) or cash
        std::ifstream f(std::filesystem::path(dir) / "net.json");
        json nj = json::parse(f, nullptr, false);
        const json feat = nj.is_object() ? nj.value("features", json::object()) : json::object();
        const bool tourney = feat.value("tourney", true), pko = feat.value("bounty", 0.0) > 0;
        const int seats = nj.is_object() ? nj.value("seats", 9) : 9;
        std::string game = pko ? "9-max bounty tournament" : tourney ? "9-max tournament" : std::to_string(seats) + "-max cash";
        std::string about = pko ? "progressive knockout (PKO) tournaments, 10-25bb: practice tournaments with bounties, advice and platforms"
                          : tourney ? "9-max tournament network, 10-25bb with ICM: practice tournaments, advice (/v1/decide) and platforms"
                                    : std::to_string(seats) + "-max cash network, 50-250bb: advice and cash platforms";
        const bool pro = nj.is_object() && nj.value("play_rules", std::string()) == "pro";
        if (pro)
            about += "; plays a poker pro's preflop way (his rule set: big blind defence, button steals, no big-blind "
                     "shoves, three-way pots folded without QQ+/AK)";
        if (nj.is_object() && nj.contains("note") && nj["note"].is_string()) about += " (" + nj["note"].get<std::string>() + ")";
        const int mined = nj.is_object() && nj.contains("mined_rules") && nj["mined_rules"].is_array() ? int(nj["mined_rules"].size()) : 0;
        if (mined) about += "; plays by " + std::to_string(mined) + " mined rule" + (mined > 1 ? "s" : "");
        a.push_back({{"name", name}, {"mined_rules", mined}, {"game", game}, {"players", 9}, {"seats", seats}, {"available", pack},
                     {"practice", pack && tourney}, {"about", about}, {"play_rules", pro ? "pro" : "standard"},
                     // the model family (pro: the pro models), from net.json, else from its rule set
                     {"family", nj.is_object() && nj.contains("family") && nj["family"].is_string() ? nj["family"].get<std::string>()
                                : pro ? "pro" : "standard"}});
    }
    return a;
}

struct TableRun {
    int id = 0;
    std::string kind = "session";  // or "practice"
    ConnectorSpec spec;
    std::string model, solver;
    int hands = 0;
    std::atomic<bool> stop{false};
    std::thread th;
    std::string status = "starting";
    json state;
    std::deque<json> recent;
    int done = 0;
    double total_bb = 0;
    json summary;
    std::vector<LuckHand> luck;
    // practice with a human seat: the table waits on the user's move
    std::mutex wait_mu;
    std::condition_variable wait_cv;
    json your_turn;       // the pending question, or null
    int answer = -2;      // the chosen slot (-2: none yet)
    int players = 9;
    bool human = false;
};

struct Hub {
    std::mutex mu;
    std::condition_variable cv;
    std::deque<std::pair<long, json>> events;
    long seq = 0;
    std::map<int, std::shared_ptr<TableRun>> tables;
    int next_id = 1;
    std::atomic<bool> quit{false};

    void publish(json e) {
        {
            std::lock_guard<std::mutex> lk(mu);
            e["seq"] = ++seq;
            events.emplace_back(seq, std::move(e));
            if (events.size() > 2000) events.pop_front();
        }
        cv.notify_all();
    }
};

Hub* g_hub = nullptr;
httplib::Server* g_srv = nullptr;
void on_signal(int) {
    if (g_hub) g_hub->quit = true;
    if (g_srv) g_srv->stop();
}

// the access token for other devices: 40 hex digits in a file only its owner can read. Created atomically with mode
// 0600 in a 0700 folder; a token file others could read is replaced, since the token may have leaked
#ifdef _WIN32
// Windows has no mode bits: a file takes its folder's access list. Owner-only here is a protected list (no inherited
// entries) granting full control to the owner and SYSTEM; only Kestrel sets one, so a token file without it may have
// been readable by others
bool owner_only(const std::filesystem::path& p) {
    PSECURITY_DESCRIPTOR sd = nullptr;
    PACL dacl = nullptr;
    if (GetNamedSecurityInfoW(p.wstring().c_str(), SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, nullptr, nullptr, &dacl,
                              nullptr, &sd) != ERROR_SUCCESS)
        return false;
    SECURITY_DESCRIPTOR_CONTROL ctl = 0;
    DWORD rev = 0;
    const bool ok = GetSecurityDescriptorControl(sd, &ctl, &rev) && (ctl & SE_DACL_PROTECTED);
    LocalFree(sd);
    return ok;
}

void make_owner_only(const std::filesystem::path& p, bool folder) {
    PSECURITY_DESCRIPTOR sd = nullptr;  // OW: the owner; SY: SYSTEM; OICI: a folder's entries pass to what it holds
    const wchar_t* sddl = folder ? L"D:P(A;OICI;FA;;;OW)(A;OICI;FA;;;SY)" : L"D:P(A;;FA;;;OW)(A;;FA;;;SY)";
    if (!ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl, SDDL_REVISION_1, &sd, nullptr))
        throw std::runtime_error("cannot build an owner-only access list");
    BOOL present = FALSE, defaulted = FALSE;
    PACL dacl = nullptr;
    GetSecurityDescriptorDacl(sd, &present, &dacl, &defaulted);
    const DWORD r = SetNamedSecurityInfoW(const_cast<wchar_t*>(p.wstring().c_str()), SE_FILE_OBJECT,
                                          DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION, nullptr,
                                          nullptr, dacl, nullptr);
    LocalFree(sd);
    if (r != ERROR_SUCCESS) throw std::runtime_error("cannot restrict " + p.string() + " to its owner");
}
#endif

std::string access_token(const std::string& file) {
    namespace fs = std::filesystem;
    std::error_code ec;
    fs::path dir = fs::path(file).parent_path();
    fs::create_directories(dir, ec);
#ifndef _WIN32
    ::chmod(dir.c_str(), 0700);
    struct stat st {};
    if (::stat(file.c_str(), &st) == 0) {
        if ((st.st_mode & 077) == 0) {
            std::ifstream in(file);
            std::string t;
            if (in >> t && t.size() >= 32) return t;
        }
        fs::remove(file, ec);
    }
#else
    make_owner_only(dir, true);
    if (fs::exists(file, ec)) {
        if (owner_only(file)) {
            std::ifstream in(file);
            std::string t;
            if (in >> t && t.size() >= 32) return t;
        }
        fs::remove(file, ec);
    }
#endif
    std::random_device rd;
    const char* hex = "0123456789abcdef";
    std::string t;
    for (int k = 0; k < 40; ++k) t += hex[rd() & 15];
#ifndef _WIN32
    int fd = ::open(file.c_str(), O_CREAT | O_EXCL | O_WRONLY, 0600);
    if (fd < 0) throw std::runtime_error("cannot create the access token file " + file);
    std::string line = t + "\n";
    bool ok = ::write(fd, line.data(), line.size()) == ssize_t(line.size());
    ::close(fd);
    if (!ok) throw std::runtime_error("cannot write the access token file " + file);
#else
    {
        std::ofstream out(file);
        out << t << "\n";
        if (!out.flush()) throw std::runtime_error("cannot write the access token file " + file);
    }
    make_owner_only(file, false);
#endif
    return t;
}

std::vector<std::string> lan_addresses() {
    std::vector<std::string> out;
#ifndef _WIN32
    ifaddrs* ifa = nullptr;
    if (getifaddrs(&ifa) == 0) {
        for (auto* i = ifa; i; i = i->ifa_next) {
            if (!i->ifa_addr || i->ifa_addr->sa_family != AF_INET) continue;
            char buf[INET_ADDRSTRLEN];
            inet_ntop(AF_INET, &reinterpret_cast<sockaddr_in*>(i->ifa_addr)->sin_addr, buf, sizeof buf);
            std::string ip = buf;
            if (ip.rfind("127.", 0) != 0 && ip.rfind("169.254.", 0) != 0) out.push_back(ip);
        }
        freeifaddrs(ifa);
    }
#else
    char name[256];
    if (gethostname(name, sizeof name) == 0) {
        addrinfo hints{}, *res = nullptr;
        hints.ai_family = AF_INET;
        if (getaddrinfo(name, nullptr, &hints, &res) == 0) {
            for (auto* r = res; r; r = r->ai_next) {
                char buf[INET_ADDRSTRLEN];
                inet_ntop(AF_INET, &reinterpret_cast<sockaddr_in*>(r->ai_addr)->sin_addr, buf, sizeof buf);
                if (std::string(buf).rfind("127.", 0) != 0) out.push_back(buf);
            }
            freeaddrinfo(res);
        }
    }
#endif
    return out;
}

void open_url(const std::string& url) {
#ifdef _WIN32
    std::string cmd = "start \"\" \"" + url + "\"";
#elif defined(__APPLE__)
    std::string cmd = "open '" + url + "' >/dev/null 2>&1 &";
#else
    std::string cmd = "xdg-open '" + url + "' >/dev/null 2>&1 &";
#endif
    if (std::system(cmd.c_str()) != 0) std::printf("open %s in your browser\n", url.c_str());
}

json table_json(const TableRun& t) {
    double bb100 = t.done ? t.total_bb / t.done * 100 : 0;
    json j = {{"id", t.id},           {"kind", t.kind}, {"players", t.players}, {"human", t.human}, {"connector", t.spec.name}, {"status", t.status}, {"model", t.model},
              {"solver", t.solver},
              {"hands_target", t.hands}, {"hands", t.done},       {"bb100", bb100},
              {"won_bb", t.total_bb}};
    if (!t.summary.is_null()) j["summary"] = t.summary;
    if (t.luck.size() >= 20) j["luck"] = luck_estimate(t.luck).to_json();
    return j;
}

std::vector<ConnectorSpec> all_connectors(const ServeOptions& o, std::vector<std::string>* errors) {
    std::vector<ConnectorSpec> out;
    for (auto& d : o.connectors)
        for (auto& c : load_connectors(d, errors))
            if (std::none_of(out.begin(), out.end(), [&](auto& x) { return x.name == c.name; })) out.push_back(c);
    return out;
}

void reply(httplib::Response& res, const json& j, int status = 200) {
    res.status = status;
    res.set_content(j.dump(), "application/json");
}

// a secret compared in time that does not depend on where the strings first differ
bool same_secret(const std::string& a, const std::string& b) {
    unsigned char d = a.size() == b.size() ? 0 : 1;
    const std::string& x = a.size() == b.size() ? b : a;  // equal lengths: compare with b; else a with itself
    for (size_t k = 0; k < a.size(); ++k) d |= static_cast<unsigned char>(a[k] ^ x[k]);
    return d == 0;
}

// a table id from the route (digits only, so only overflow can fail): -1 when it is out of range
int table_id(const std::string& digits) {
    try {
        return std::stoi(digits);
    } catch (const std::exception&) {
        return -1;
    }
}

}

int serve(const ServeOptions& o) {
    Hub hub;
    g_hub = &hub;
    // ended tables (finished, stopped, failed) stay listed for the app, the newest kEndedKept of them; older ones are
    // dropped when a table starts. Each is joined first: a TableRun destroyed with a joinable thread ends the process
    constexpr size_t kEndedKept = 50;
    auto prune_ended = [&hub] {
        std::vector<std::shared_ptr<TableRun>> gone;
        {
            std::lock_guard<std::mutex> lk(hub.mu);
            std::vector<int> ended;  // ids ascend, so oldest first
            for (auto& [id, t] : hub.tables)
                if (t->status == "finished" || t->status == "stopped" || t->status == "failed") ended.push_back(id);
            for (size_t k = 0; k + kEndedKept < ended.size(); ++k) {
                gone.push_back(hub.tables[ended[k]]);
                hub.tables.erase(ended[k]);
            }
        }
        for (auto& t : gone)  // outside the lock: a table's thread publishes its last event under it
            if (t->th.joinable()) t->th.join();
    };
    Engines engines;
    std::string pack_problem;
    if (!std::filesystem::exists(std::filesystem::path(o.pack) / "tree.tsv"))
        pack_problem = "the heads-up data pack is not installed (looked in " + o.pack + ")";
    httplib::Server srv;
    g_srv = &srv;
    srv.set_payload_max_length(16 << 20);  // a request body past 16 MB is refused (413) rather than held in memory
    // a handler that throws on malformed input (a JSON field of the wrong type, a number out of range) answers 400 with
    // the reason; anything else is still a 500
    srv.set_exception_handler([](const httplib::Request&, httplib::Response& res, std::exception_ptr ep) {
        try {
            std::rethrow_exception(ep);
        } catch (const json::exception& e) {
            reply(res, {{"error", std::string("bad request: ") + e.what()}}, 400);
        } catch (const std::invalid_argument& e) {
            reply(res, {{"error", std::string("bad request: ") + e.what()}}, 400);
        } catch (const std::out_of_range& e) {
            reply(res, {{"error", std::string("bad request: ") + e.what()}}, 400);
        } catch (const std::exception& e) {
            reply(res, {{"error", e.what()}}, 500);
        } catch (...) {
            reply(res, {{"error", "internal error"}}, 500);
        }
    });

    srv.Get("/v1/health", [&](const httplib::Request&, httplib::Response& res) {
        std::lock_guard<std::mutex> lk(hub.mu);
        int running = 0;
        for (auto& [id, t] : hub.tables) running += t->status == "playing";
        reply(res, {{"ok", true}, {"version", VERSION}, {"tables", hub.tables.size()}, {"playing", running}});
    });

    // the opponents' statistics, by platform and username, kept in the sessions folder across sessions
    static OpponentBook opponents(o.out + "/opponents.json");
    // the database: every session's and practice table's hands, and the opponents (the files are still written)
    static std::unique_ptr<Store> store;
    if (!o.db.empty()) {
        try {
            store = std::make_unique<Store>(o.db);
            opponents.set_store(store.get());
        } catch (const std::exception& e) {
            std::fprintf(stderr, "kestreld: %s; continuing with files only\n", e.what());
        }
    }
    Store* db = store.get();
    auto int_param = [](const httplib::Request& req, const char* k, int dflt, int lo, int hi) {
        if (!req.has_param(k)) return dflt;
        try {
            return std::clamp(std::stoi(req.get_param_value(k)), lo, hi);
        } catch (const std::exception&) {
            return dflt;
        }
    };
    // GET /v1/db: where the database is and how much it holds
    srv.Get("/v1/db", [&](const httplib::Request&, httplib::Response& res) {
        if (!db) return reply(res, {{"enabled", false}});
        try {
            json j = db->stats();
            j["enabled"] = true;
            reply(res, j);
        } catch (const std::exception& e) {
            reply(res, {{"error", e.what()}}, 500);
        }
    });
    // GET /v1/db/sessions?limit=&offset=: sessions newest first, with their hands and result
    srv.Get("/v1/db/sessions", [&](const httplib::Request& req, httplib::Response& res) {
        if (!db) return reply(res, {{"error", "no database"}}, 404);
        try {
            reply(res, {{"sessions", db->sessions(int_param(req, "limit", 100, 1, 1000), int_param(req, "offset", 0, 0, 1 << 30))}});
        } catch (const std::exception& e) {
            reply(res, {{"error", e.what()}}, 500);
        }
    });
    // GET /v1/spots/similar?spot=ID&k=10: the stored spots most like a stored one (same model, cosine similarity of
    // the network's embeddings), each with its hand; POST /v1/decide with "similar": k does the same for a new spot
    srv.Get("/v1/spots/similar", [&](const httplib::Request& req, httplib::Response& res) {
        if (!db) return reply(res, {{"error", "no database"}}, 404);
        try {
            const int64_t id = int_param(req, "spot", 0, 0, 1 << 30);
            std::string model;
            auto v = db->spot_vec(id, &model);
            if (v.empty()) return reply(res, {{"error", "no spot " + std::to_string(id)}}, 404);
            reply(res, {{"spot", id}, {"model", model}, {"similar", db->similar(model, v, int_param(req, "k", 10, 1, 100), id)}});
        } catch (const std::exception& e) {
            reply(res, {{"error", e.what()}}, 500);
        }
    });
    // GET /v1/hands?session=&connector=&limit=&offset=: hands newest first, each with its whole record
    srv.Get("/v1/hands", [&](const httplib::Request& req, httplib::Response& res) {
        if (!db) return reply(res, {{"error", "no database"}}, 404);
        try {
            reply(res, {{"hands", db->hands(int_param(req, "session", 0, 0, 1 << 30),
                                            req.has_param("connector") ? req.get_param_value("connector") : "",
                                            int_param(req, "limit", 100, 1, 1000), int_param(req, "offset", 0, 0, 1 << 30))}});
        } catch (const std::exception& e) {
            reply(res, {{"error", e.what()}}, 500);
        }
    });
    // collusion: soft play between pairs of the other players, from the whole-table records (behaviour.hpp)
    srv.Get("/v1/collusion", [&](const httplib::Request& req, httplib::Response& res) {
        if (!db) return reply(res, {{"error", "no database"}}, 404);
        try {
            std::string me;
            auto t = db->tables(req.has_param("connector") ? req.get_param_value("connector") : "", &me);
            auto pairs = to_json(soft_play(t, me));
            json flagged = json::array();
            for (auto& p : pairs)
                if (p["flagged"].get<bool>()) flagged.push_back(p["pair"]);
            reply(res, {{"hands", t.size()}, {"me", me}, {"flagged", flagged}, {"pairs", pairs},
                        {"method", "soft play: each pair's bets into and folds to the partner after the flop, against "
                                   "logistic main effects, in both directions; Holm over pairs at 0.05"}});
        } catch (const std::exception& e) {
            reply(res, {{"error", e.what()}}, 500);
        }
    });
    srv.Get("/v1/opponents", [&](const httplib::Request& req, httplib::Response& res) {
        if (req.has_param("platform") && req.has_param("player")) {  // one player: statistics, profile, look-alikes
            const std::string p = req.get_param_value("platform"), who = req.get_param_value("player");
            json all = opponents.platform(p);
            if (!all.contains(who)) return reply(res, {{"error", "no player " + who + " on " + p}}, 404);
            return reply(res, {{"platform", p}, {"player", who}, {"stats", all[who]},
                               {"like", opponents.similar(p, who, 5, req.has_param("all"))}});
        }
        if (req.has_param("platform")) return reply(res, {{"platform", req.get_param_value("platform")},
                                                          {"players", opponents.platform(req.get_param_value("platform"))}});
        reply(res, {{"platforms", opponents.platforms()}});
    });

    // the desktop app restarts the server after changing settings; only from this computer
    // (a request through a public host name is never from this computer, even when its proxy runs here)
    srv.Post("/v1/admin/shutdown", [&](const httplib::Request& req, httplib::Response& res) {
        const auto host = req.get_header_value("Host");
        const bool via_public = std::find(o.public_hosts.begin(), o.public_hosts.end(), host) != o.public_hosts.end();
        if ((req.remote_addr != "127.0.0.1" && req.remote_addr != "::1") || via_public)
            return reply(res, {{"error", "only from this computer"}}, 403);
        reply(res, {{"stopping", true}});
        std::thread([&srv] {
            std::this_thread::sleep_for(std::chrono::milliseconds(200));
            srv.stop();
        }).detach();
    });

    // the folders are read on every request, so a file copied in by hand is played at once; reload says so explicitly
    // (and reports files that do not load) for clients that expect a reload step
    auto list_connectors = [&](const httplib::Request&, httplib::Response& res) {
        std::vector<std::string> errors;
        json a = json::array();
        for (auto& c : all_connectors(o, &errors))
            a.push_back({{"name", c.name}, {"codec", c.codec}, {"players", c.players}, {"path", c.path},
                         {"hosts", c.hosts}, {"env", c.env}, {"big", c.big}, {"stack", c.stack},
                         {"mine", !o.connectors_mine.empty() &&
                                      std::filesystem::path(c.path).parent_path() == std::filesystem::path(o.connectors_mine)}});
        reply(res, {{"connectors", a}, {"not_loaded", errors}, {"can_add", !o.connectors_mine.empty()},
                    {"folders", o.connectors}, {"added_to", o.connectors_mine}});
    };
    srv.Get("/v1/connectors", list_connectors);
    srv.Post("/v1/connectors/reload", list_connectors);

    // adding and removing connectors: from this computer only. A connector says where Kestrel connects and which
    // KESTREL_* variables (API keys) it sends there, so another device, even with the access token, may not add one
    auto this_computer = [&](const httplib::Request& req) {
        const std::string host = req.get_header_value("Host");
        const bool via_public = std::find(o.public_hosts.begin(), o.public_hosts.end(), host) != o.public_hosts.end();
        // the pre-routing check has already required the token from anywhere but this computer
        return o.remote_connector_edits || ((req.remote_addr == "127.0.0.1" || req.remote_addr == "::1") && !via_public);
    };
    srv.Post("/v1/connectors", [&, this_computer](const httplib::Request& req, httplib::Response& res) {
        if (!this_computer(req)) return reply(res, {{"error", "connectors are added on this computer only (or start Kestrel with --connector-edits token)"}}, 403);
        if (o.connectors_mine.empty()) return reply(res, {{"error", "this server has no folder for added connectors"}}, 409);
        json body = json::parse(req.body, nullptr, false);
        if (body.is_discarded() || !body.is_object() || !body.contains("text") || !body["text"].is_string())
            return reply(res, {{"error", "need text (the connector file's YAML or JSON)"}}, 400);
        std::vector<std::string> taken;
        for (auto& d : o.connectors)
            if (std::filesystem::path(d) != std::filesystem::path(o.connectors_mine))
                for (auto& c : load_connectors(d)) taken.push_back(c.name);
        try {
            auto c = install_connector(body["text"].get<std::string>(), o.connectors_mine, taken,
                                       body.value("replace", false));
            reply(res, {{"added", c.name}, {"codec", c.codec}, {"players", c.players}, {"hosts", c.hosts}, {"env", c.env}});
        } catch (const std::exception& x) {
            reply(res, {{"error", x.what()}}, 400);
        }
    });
    srv.Delete(R"(/v1/connectors/([A-Za-z0-9._-]{1,64}))", [&, this_computer](const httplib::Request& req, httplib::Response& res) {
        if (!this_computer(req)) return reply(res, {{"error", "connectors are removed on this computer only (or start Kestrel with --connector-edits token)"}}, 403);
        const std::string name = req.matches[1];
        if (o.connectors_mine.empty() || !remove_connector(name, o.connectors_mine))
            return reply(res, {{"error", "no added connector named " + name + " (Kestrel's own cannot be removed)"}}, 404);
        reply(res, {{"removed", name}});
    });

    srv.Get("/v1/engines", [&](const httplib::Request&, httplib::Response& res) {
        reply(res, {{"models", models_json(o)}, {"solvers", solvers_json(o)},
                    {"default", {{"model", "hu-blueprint"}, {"solver", "none"}}}});
    });

    srv.Post("/v1/sessions", [&](const httplib::Request& req, httplib::Response& res) {
        json body = json::parse(req.body, nullptr, false);
        if (body.is_discarded() || !body.is_object() || !body.contains("connector") || !body["connector"].is_string())
            return reply(res, {{"error", "need connector (a name)"}}, 400);
        for (const char* k : {"model", "solver"})
            if (body.contains(k) && !body[k].is_string()) return reply(res, {{"error", std::string(k) + " must be a string"}}, 400);
        for (const char* k : {"hands", "tournaments"})
            if (body.contains(k) && !body[k].is_number_integer())
                return reply(res, {{"error", std::string(k) + " must be a whole number"}}, 400);
        std::string name = body["connector"];
        int hands = std::clamp(body.value("hands", 100), 1, 1000000);
        std::vector<std::string> errors;
        auto cs = all_connectors(o, &errors);
        auto it = std::find_if(cs.begin(), cs.end(), [&](auto& c) { return c.name == name; });
        if (it == cs.end()) return reply(res, {{"error", "no connector " + name}}, 404);
        const bool table9 = it->codec == "structured";
        auto ms = nine_max_models(o);
        std::string model = body.value("model", table9 ? (ms.empty() ? "" : ms.front().first) : "hu-blueprint");
        std::string solver = body.value("solver", "none");
        std::string net_dir;
        if (table9) {
            auto m = std::find_if(ms.begin(), ms.end(), [&](auto& x) { return x.first == model; });
            if (m == ms.end()) return reply(res, {{"error", "no 9-max model " + model + " for this connector"}}, 400);
            if (!nine_max_solver(solver))
                return reply(res, {{"error", "9-max tables take solver none, search, search-robust or search-exploit"}}, 400);
            net_dir = m->second;
        } else {
            if (model != "hu-blueprint") return reply(res, {{"error", "model " + model + " cannot play this connector"}}, 400);
            if (solver == "search" || solver == "search-robust" || solver == "search-exploit")
                return reply(res, {{"error", "search is for 9-max tables"}}, 400);
            bool known = false;
            for (auto& x : solvers_json(o))
                if (x["name"] == solver && x["available"] == true) known = true;
            if (!known) return reply(res, {{"error", "solver " + solver + " is not available"}}, 400);
        }
        const int tournaments = std::clamp(body.value("tournaments", 1), 1, 10000);
        // everything that can refuse the request comes before the table exists: a refusal leaves no table behind
        if (!pack_problem.empty()) return reply(res, {{"error", pack_problem}}, 400);
        std::shared_ptr<HUBlueprint> engine;
        std::shared_ptr<Net> net;
        try {
            if (table9) {
                buckets_init(o.pack);
                net = engines.net(net_dir);
            } else {
                engine = engines.get(o, model, solver);
            }
        } catch (const std::exception& e) {
            return reply(res, {{"error", e.what()}}, 400);
        }
        prune_ended();
        auto t = std::make_shared<TableRun>();
        {
            std::lock_guard<std::mutex> lk(hub.mu);
            t->id = hub.next_id++;
            t->spec = *it;
            t->hands = hands;
            t->model = model, t->solver = solver;
            t->players = it->players;  // the connector's table size: the web app draws 2 as heads-up, more as a 9-max table
            hub.tables[t->id] = t;
        }
        hub.publish({{"type", "table"}, {"table", t->id}, {"connector", name}, {"status", "starting"}, {"model", model},
                     {"solver", solver}, {"players", t->players}});
        t->th = std::thread([&hub, engine, net, tournaments, &o, t, db] {
            SessionPlan plan;
            plan.model = t->model, plan.solver = t->solver;
            plan.hands = t->hands;
            plan.tournaments = tournaments;
            plan.opponents = &opponents;
            plan.store = db;
            if (t->solver == "search" || t->solver == "search-robust" || t->solver == "search-exploit")
                plan.search_samples = o.search_samples, plan.search_robust = t->solver == "search-robust",
                plan.search_exploit = t->solver == "search-exploit";
            plan.out_dir = o.out + "/" + std::to_string(t->id) + "-" + t->spec.name;
            plan.seed = uint64_t(t->id) * 7919;
            auto set_status = [&](const std::string& s) {
                {
                    std::lock_guard<std::mutex> lk(hub.mu);
                    t->status = s;
                }
                hub.publish({{"type", "table"}, {"table", t->id}, {"connector", t->spec.name}, {"status", s}});
            };
            set_status("playing");
            try {
                auto on_event = [&](const json& e) {
                        json ev = e;
                        ev["table"] = t->id;
                        ev["connector"] = t->spec.name;
                        LuckHand lh;
                        bool lucky = false;
                        if (e["type"] == "hand" && t->spec.codec == "acpc") {
                            try {
                                lucky = luck_hand(e, t->spec.big, t->spec.stack, lh);
                            } catch (const std::exception&) {
                            }
                        }
                        {
                            std::lock_guard<std::mutex> lk(hub.mu);
                            if (lucky) t->luck.push_back(lh);
                            if (e["type"] == "hand") {
                                ++t->done;
                                t->total_bb += e["result_bb"].get<double>();
                                t->recent.push_back(e);
                                if (t->recent.size() > 50) t->recent.pop_front();
                                ev["hands"] = t->done;
                                ev["bb100"] = t->total_bb / t->done * 100;
                                ev["won_bb"] = t->total_bb;
                                if (t->luck.size() >= 20) ev["luck"] = luck_estimate(t->luck).to_json();
                            }
                            t->state = ev;
                        }
                        hub.publish(ev);
                    };
                auto sum = net ? run_ninemax_session(t->spec, plan, *net, nullptr, &t->stop, on_event)
                               : run_session(t->spec, plan, *engine, nullptr, &t->stop, on_event);
                {
                    std::lock_guard<std::mutex> lk(hub.mu);
                    t->summary = sum.to_json();
                }
                set_status(t->stop ? "stopped" : "finished");
            } catch (const std::exception& e) {
                {
                    std::lock_guard<std::mutex> lk(hub.mu);
                    t->summary = {{"error", e.what()}};
                }
                set_status(t->stop ? "stopped" : "failed");  // stopped during an outage: the wait ends by throwing
            }
        });
        reply(res, {{"id", t->id}}, 201);
    });

    // a practice tournament: a 9-max network in every seat, played at a watchable pace. A match between models:
    //   "seats": ["nm25", "you", "nm46", ...]  the table in order round it, 2-9 seats, "you" (at most one) the user;
    //   "models": ["nm25", "nm46"]             or a list cycled over "players" seats (9 unless given), "you" allowed.
    // "rotate" (default true) moves everyone one seat round the table each tournament, so position luck evens out:
    // seat k goes to list[(k + t) % N] in tournament t. Every hand carries a leaderboard ("match"): per model, the mean
    // prize per seat over the finished tournaments, its edge over an equal share, and that mean's standard error
    srv.Post("/v1/practice", [&](const httplib::Request& req, httplib::Response& res) {
        json body = json::parse(req.body, nullptr, false);
        if (body.is_discarded()) return reply(res, {{"error", "bad JSON"}}, 400);
        std::vector<std::string> names;  // "" is the user's seat
        const bool by_seat = body.contains("seats");
        if (by_seat || body.contains("models")) {
            const json& l = body[by_seat ? "seats" : "models"];
            if (!l.is_array()) return reply(res, {{"error", "seats and models: a list of model names (or \"you\")"}}, 400);
            for (auto& x : l) {
                if (!x.is_string()) return reply(res, {{"error", "seats and models: names only"}}, 400);
                std::string nm = x.get<std::string>();
                names.push_back(nm == "you" || nm == "You" ? "" : nm);
            }
            if (names.size() < 2 || names.size() > 9) return reply(res, {{"error", "seats and models: 2 to 9 entries"}}, 400);
            if (std::count(names.begin(), names.end(), "") > 1) return reply(res, {{"error", "one seat for you at most"}}, 400);
            if (std::count(names.begin(), names.end(), "") == int(names.size()))
                return reply(res, {{"error", "the table needs at least one model"}}, 400);
        } else {
            names.push_back(body.value("model", ""));
        }
        auto ms = nine_max_models(o);
        if (!pack_problem.empty()) return reply(res, {{"error", pack_problem}}, 400);
        if (names.size() == 1 && names[0].empty() && !ms.empty()) names[0] = ms.front().first;  // no model: the default
        std::vector<std::shared_ptr<Net>> nets;  // one per name, the same object for a repeated name
        try {
            buckets_init(o.pack);
            std::map<std::string, std::shared_ptr<Net>> loaded;
            std::shared_ptr<Net> first;  // every model must be able to share a table with the first
            for (auto& nm : names) {
                if (nm.empty() && names.size() > 1) {  // the user's seat
                    nets.push_back(nullptr);
                    continue;
                }
                auto it = std::find_if(ms.begin(), ms.end(), [&](auto& m) { return m.first == nm; });
                if (it == ms.end()) return reply(res, {{"error", "no 9-max model " + nm}}, 404);
                auto& n = loaded[nm];
                if (!n) n = std::make_shared<Net>(it->second);
                if (!first) first = n;
                std::string why = practice_mismatch(first->info(), n->info());
                if (!why.empty()) return reply(res, {{"error", "these models cannot play each other: " + why}}, 400);
                nets.push_back(n);
            }
        } catch (const std::exception& e) {
            return reply(res, {{"error", e.what()}}, 400);
        }
        const bool match = names.size() > 1;
        const bool rotate = body.value("rotate", true);
        std::string model;  // the table's title: each player once, in seat order
        std::vector<std::string> seen;
        for (auto& nm : names) {
            std::string x = nm.empty() ? "you" : nm;
            if (std::find(seen.begin(), seen.end(), x) != seen.end()) continue;
            model += (seen.empty() ? "" : " vs ") + x, seen.push_back(x);
        }
        std::shared_ptr<Net> net;
        for (auto& n : nets)
            if (n && !net) net = n;
        PracticeConfig pc;
        pc.players = by_seat ? int(names.size()) : std::clamp(body.value("players", 9), 2, 9);
        pc.avg_bb = std::clamp(body.value("avg_bb", 20.0), 5.0, 60.0);
        int hands = std::clamp(body.value("hands", 300), 1, 100000);
        int pace = std::clamp(body.value("pace_ms", 700), 0, 5000);
        pc.human = match ? std::count(names.begin(), names.end(), "") == 1 : body.value("human", false);
        {  // the player's name, saved with every hand: printable, at most 40 characters ("You" when none)
            std::string nm;
            for (char ch : body.value("player", std::string()))
                if (ch >= 32 && ch < 127 && nm.size() < 40) nm += ch;
            while (!nm.empty() && nm.back() == ' ') nm.pop_back();
            while (!nm.empty() && nm.front() == ' ') nm.erase(nm.begin());
            if (!nm.empty()) pc.human_name = nm;
        }
        // knockout bounties: a PKO model plays with the share it trained with unless told otherwise; others never
        pc.bounty = net->info().feat_bounty > 0 ? std::clamp(body.value("bounty", net->info().feat_bounty), 0.0, 0.9) : 0.0;
        prune_ended();
        auto t = std::make_shared<TableRun>();
        {
            std::lock_guard<std::mutex> lk(hub.mu);
            t->id = hub.next_id++;
            t->kind = "practice", t->model = model, t->solver = "none", t->hands = hands;
            t->players = pc.players, t->human = pc.human;
            t->spec.name = "practice";
            hub.tables[t->id] = t;
        }
        hub.publish({{"type", "table"}, {"table", t->id}, {"connector", "practice"}, {"kind", "practice"},
                     {"status", "playing"}, {"model", model}, {"solver", "none"}, {"players", pc.players},
                     {"human", pc.human}});
        const std::string logdir = o.out + "/" + std::to_string(t->id) + "-practice";
        t->th = std::thread([&hub, t, net, nets, names, match, rotate, pc, pace, logdir, db, model] {
            {
                std::lock_guard<std::mutex> lk(hub.mu);
                t->status = "playing";
            }
            std::error_code ec;
            std::filesystem::create_directories(logdir, ec);
            std::ofstream log(logdir + "/hands.jsonl", std::ios::app);  // every hand, for study afterwards
            int64_t sid = 0;
            auto in_db = [&](auto f) {  // the database is a copy of the file: an error never stops the table
                if (!db) return;
                try {
                    f();
                } catch (const std::exception&) {
                }
            };
            in_db([&] { sid = db->begin_session("practice", "practice", model, "none", logdir); });
            uint64_t round = 0;
            // the match leaderboard: per model, the seats it held in finished tournaments and their prizes
            struct Score {
                int seats = 0, firsts = 0, paid = 0;
                double prize = 0, prize2 = 0;
            };
            std::map<std::string, Score> score;
            int finished = 0;
            double fair = 0;  // a seat's share of the prizes when every seat is equal
            for (int k = 0; k < pc.players && k < int(pc.payouts.size()); ++k) fair += pc.payouts[k];
            fair = ((1 - std::clamp(pc.bounty, 0.0, 0.9)) * fair + std::clamp(pc.bounty, 0.0, 0.9)) / pc.players;
            auto board = [&] {
                json a = json::array();
                for (auto& [m, x] : score) {
                    const double mean = x.seats ? x.prize / x.seats : 0;
                    const double var = x.seats > 1 ? std::max(0.0, (x.prize2 - x.seats * mean * mean) / (x.seats - 1)) : 0;
                    a.push_back({{"model", m}, {"seats", x.seats}, {"prize", mean}, {"edge", mean - fair},
                                 {"se", x.seats > 1 ? std::sqrt(var / x.seats) : 0.0}, {"firsts", x.firsts},
                                 {"paid", x.paid}});
                }
                std::sort(a.begin(), a.end(), [](const json& x, const json& y) { return x["prize"] > y["prize"]; });
                return json{{"tournaments", finished}, {"fair", fair}, {"models", a}};
            };
            while (!t->stop && t->done < t->hands) {
                PracticeConfig c = pc;
                c.seed = uint64_t(t->id) * 1000003 + round;
                std::vector<PracticeSeat> lineup;
                for (size_t k = 0; k < names.size(); ++k) {
                    size_t j = (k + (rotate ? round : 0)) % names.size();
                    lineup.push_back({names[j], nets[j].get()});
                }
                ++round;
                PracticeTournament tour = match ? PracticeTournament(lineup, c) : PracticeTournament(*net, c, "Kestrel");
                while (!tour.over() && !t->stop && t->done < t->hands) {
                    auto ask = [&](const json& q) {
                        json ev = q;
                        ev["table"] = t->id, ev["connector"] = "practice", ev["kind"] = "practice";
                        {
                            std::lock_guard<std::mutex> lk(t->wait_mu);
                            t->your_turn = ev;
                            t->answer = -2;
                        }
                        {
                            std::lock_guard<std::mutex> lk(hub.mu);
                            t->state = ev;
                        }
                        hub.publish(ev);
                        std::unique_lock<std::mutex> lk(t->wait_mu);
                        t->wait_cv.wait(lk, [&] { return t->answer != -2 || t->stop; });
                        t->your_turn = nullptr;
                        return t->stop ? -1 : t->answer;
                    };
                    tour.play_hand([&](const json& e) {
                        json ev = e;
                        ev["table"] = t->id, ev["connector"] = "practice", ev["kind"] = "practice";
                        ev["tournament"] = round;
                        if (match && e["type"] == "practice_hand") {
                            if (e["over"].get<bool>()) {  // score the finished tournament, seat by seat
                                ++finished;
                                for (auto& r : e["standings"]) {
                                    Score& x = score[r["model"].get<std::string>()];  // "You" for the user
                                    const double p = r["prize"].get<double>();
                                    ++x.seats, x.prize += p, x.prize2 += p * p;
                                    x.firsts += r["place"] == 1, x.paid += p > 0;
                                }
                            }
                            ev["match"] = board();
                        }
                        // the record keeps the whole hand (every player's cards, the full board, the networks'
                        // probabilities); what is shown and sent to the screens never does
                        json shown = ev;
                        shown.erase("private");
                        {
                            std::lock_guard<std::mutex> lk(hub.mu);
                            if (e["type"] == "practice_hand") ev["hands"] = shown["hands"] = ++t->done, t->summary = e["standings"];
                            t->state = shown;
                        }
                        hub.publish(shown);
                        if (e["type"] == "practice_hand" && log) log << ev.dump() << "\n" << std::flush;
                        if (e["type"] == "practice_hand" && sid) {
                            json row = ev;
                            row.erase("private");  // the database is served (/v1/hands): the hidden cards stay in the file
                            row["model"] = model;
                            in_db([&] { db->add_hand(sid, row); });
                        }
                        if (pace && e["type"] == "practice_decision") std::this_thread::sleep_for(std::chrono::milliseconds(pace));
                    }, pc.human ? std::function<int(const json&)>(ask) : nullptr);
                    if (pace) std::this_thread::sleep_for(std::chrono::milliseconds(pace * 2));
                }
            }
            {
                std::lock_guard<std::mutex> lk(hub.mu);
                t->status = t->stop ? "stopped" : "finished";
            }
            if (match) std::ofstream(logdir + "/match.json") << board().dump(1) << "\n";
            if (sid) {
                json standings;
                {
                    std::lock_guard<std::mutex> lk(hub.mu);
                    standings = t->summary;
                }
                in_db([&] { db->end_session(sid, standings); });
            }
            hub.publish({{"type", "table"}, {"table", t->id}, {"connector", "practice"}, {"kind", "practice"},
                         {"status", t->stop ? "stopped" : "finished"}});
        });
        reply(res, {{"id", t->id}}, 201);
    });

    // the user's move at a practice table: {"slot": n}, one of the choices of the pending practice_your_turn
    srv.Post(R"(/v1/practice/(\d+)/act)", [&](const httplib::Request& req, httplib::Response& res) {
        std::shared_ptr<TableRun> t;
        {
            const int id = table_id(req.matches[1]);
            if (id < 0) return reply(res, {{"error", "table id out of range"}}, 400);
            std::lock_guard<std::mutex> lk(hub.mu);
            auto it = hub.tables.find(id);
            if (it == hub.tables.end()) return reply(res, {{"error", "no such table"}}, 404);
            t = it->second;
        }
        json body = json::parse(req.body, nullptr, false);
        if (body.is_discarded() || !body.contains("slot") || !body["slot"].is_number_integer())
            return reply(res, {{"error", "need slot"}}, 400);
        int slot = body["slot"];
        {
            std::lock_guard<std::mutex> lk(t->wait_mu);
            if (t->your_turn.is_null()) return reply(res, {{"error", "not your turn"}}, 409);
            bool ok = false;
            for (auto& c : t->your_turn["choices"]) ok = ok || c["slot"] == slot;
            if (!ok) return reply(res, {{"error", "not a legal move"}}, 400);
            t->answer = slot;
        }
        t->wait_cv.notify_all();
        reply(res, {{"ok", true}});
    });

    // advice for one spot. Heads-up: {"game": "headsup", "action": ACPC string, "pos": 0|1, "hole": [..], "board": [..],
    // "solver": none|kestrel-river|texassolver}
    // prize equity for stacks and payouts (place 1 first): model mh (Malmuth-Harville, what the networks read) or mw
    // (Malmuth-Weitzman), for analysis
    srv.Post("/v1/icm", [&](const httplib::Request& req, httplib::Response& res) {
        json b = json::parse(req.body, nullptr, false);
        if (!b.is_object()) return reply(res, {{"error", "bad JSON"}}, 400);
        try {
            auto st = b.at("stacks").get<std::vector<double>>();
            auto pay = b.at("payouts").get<std::vector<double>>();
            if (st.empty() || st.size() > 20) return reply(res, {{"error", "1 to 20 stacks"}}, 400);
            std::string model = b.value("model", "mh");
            if (model != "mh" && model != "mw") return reply(res, {{"error", "model is mh or mw"}}, 400);
            reply(res, {{"equity", model == "mw" ? icm_mw(st, pay) : icm(st, pay)}, {"model", model}});
        } catch (const std::exception& e) {
            reply(res, {{"error", e.what()}}, 400);
        }
    });

    srv.Post("/v1/decide", [&](const httplib::Request& req, httplib::Response& res) {
        json b = json::parse(req.body, nullptr, false);
        if (b.is_discarded()) return reply(res, {{"error", "bad JSON"}}, 400);
        std::string game = b.value("game", "");
        if (game != "headsup" && game != "ninemax") return reply(res, {{"error", "game must be headsup or ninemax"}}, 400);
        if (!pack_problem.empty()) return reply(res, {{"error", pack_problem}}, 400);
        if (game == "ninemax") {
            auto ms = nine_max_models(o);
            if (ms.empty()) return reply(res, {{"error", "no 9-max model is installed"}}, 404);
            std::string model = b.value("model", ms.front().first);
            auto it = std::find_if(ms.begin(), ms.end(), [&](auto& m) { return m.first == model; });
            if (it == ms.end()) return reply(res, {{"error", "no 9-max model " + model}}, 404);
            try {
                const std::string solver = b.value("solver", "none");
                if (!nine_max_solver(solver))
                    return reply(res, {{"error", "solver is none, search, search-robust or search-exploit"}}, 400);
                SearchConfig sc;
                sc.samples = std::clamp(b.value("samples", o.search_samples), 1024, 4096), sc.robust = solver == "search-robust";
                if (solver == "search-exploit") sc.exploit_weight = 0.5;  // tilts: the request's "exploit" {id: {fold, call, raise}}
                sc.seed = std::random_device{}();
                buckets_init(o.pack);
                auto adv = ninemax_decide(*engines.net(it->second), NMSpot::from_json(b), solver == "none" ? nullptr : &sc);
                json j = adv.to_json();
                j["model"] = model, j["solver"] = solver;
                if (const int k = std::clamp(b.value("similar", 0), 0, 100); k > 0 && db && adv.error.empty())
                    j["similar"] = db->similar(model, adv.embedding, k);
                return reply(res, j, adv.error.empty() ? 200 : 400);
            } catch (const std::exception& e) {
                return reply(res, {{"error", e.what()}}, 400);
            }
        }
        try {
            // a heads-up solver this server has: each name would cache its own engine (a copy of the pack)
            const std::string solver = b.value("solver", "none");
            bool known = false;
            for (auto& x : solvers_json(o))
                if (x["name"] == solver && x["available"] == true && !x.contains("players")) known = true;
            if (!known) return reply(res, {{"error", "solver " + solver + " is not available"}}, 400);
            auto eng = engines.get(o, "hu-blueprint", solver);
            HUSpot sp;
            acpc::Game g{b.value("big", 100), b.value("stack", 20000)};
            if (!acpc::spot(b.value("action", ""), b.value("pos", 0), b.value("hole", std::vector<std::string>{}),
                            b.value("board", std::vector<std::string>{}), g, sp))
                return reply(res, {{"error", "it is not this position's turn in that action string"}}, 400);
            auto ans = eng->decide(sp);
            json opts = json::array();
            for (auto& x : ans.options)
                opts.push_back({{"action", x.kind == 'f' ? "fold" : x.kind == 'k' ? (sp.facing ? "call" : "check") : "raise"},
                                {"to", x.to}, {"prob", x.prob}, {"send", acpc::encode(x, sp)}});
            reply(res, {{"on_tree", ans.on_tree}, {"resolved", ans.resolved}, {"floored", ans.floored},
                        {"options", opts}});
        } catch (const std::exception& e) {
            reply(res, {{"error", e.what()}}, 400);
        }
    });

    srv.Get("/v1/sessions", [&](const httplib::Request&, httplib::Response& res) {
        std::lock_guard<std::mutex> lk(hub.mu);
        json a = json::array();
        for (auto& [id, t] : hub.tables) a.push_back(table_json(*t));
        reply(res, {{"sessions", a}, {"seq", hub.seq}});
    });

    srv.Get(R"(/v1/sessions/(\d+))", [&](const httplib::Request& req, httplib::Response& res) {
        const int id = table_id(req.matches[1]);
        if (id < 0) return reply(res, {{"error", "table id out of range"}}, 400);
        std::lock_guard<std::mutex> lk(hub.mu);
        auto it = hub.tables.find(id);
        if (it == hub.tables.end()) return reply(res, {{"error", "no such table"}}, 404);
        json j = table_json(*it->second);
        j["state"] = it->second->state;
        j["recent"] = json(it->second->recent);
        reply(res, j);
    });

    srv.Delete(R"(/v1/sessions/(\d+))", [&](const httplib::Request& req, httplib::Response& res) {
        const int id = table_id(req.matches[1]);
        if (id < 0) return reply(res, {{"error", "table id out of range"}}, 400);
        std::lock_guard<std::mutex> lk(hub.mu);
        auto it = hub.tables.find(id);
        if (it == hub.tables.end()) return reply(res, {{"error", "no such table"}}, 404);
        it->second->stop = true;
        it->second->wait_cv.notify_all();
        reply(res, {{"stopping", it->first}});
    });

    srv.Get("/v1/events", [&](const httplib::Request& req, httplib::Response& res) {
        long from = 0;
        auto number = [](const std::string& v, long& out) {
            try {
                size_t used = 0;
                out = std::stol(v, &used);
                return used == v.size();
            } catch (const std::exception&) {
                return false;
            }
        };
        if (req.has_header("Last-Event-ID")) {
            if (!number(req.get_header_value("Last-Event-ID"), from))
                return reply(res, {{"error", "Last-Event-ID must be an event number"}}, 400);
        } else if (req.has_param("from")) {
            if (!number(req.get_param_value("from"), from)) return reply(res, {{"error", "from must be an event number"}}, 400);
        } else {
            std::lock_guard<std::mutex> lk(hub.mu);
            from = hub.seq;
        }
        auto last = std::make_shared<long>(from);
        res.set_header("Cache-Control", "no-cache");
        res.set_chunked_content_provider("text/event-stream", [&hub, last](size_t, httplib::DataSink& sink) {
            std::vector<std::pair<long, json>> out;
            {
                std::unique_lock<std::mutex> lk(hub.mu);
                hub.cv.wait_for(lk, std::chrono::seconds(15),
                                [&] { return hub.quit || (!hub.events.empty() && hub.events.back().first > *last); });
                for (auto& e : hub.events)
                    if (e.first > *last) out.push_back(e);
            }
            if (hub.quit) {
                sink.done();
                return false;
            }
            std::string chunk;
            if (out.empty()) chunk = ": keep-alive\n\n";
            for (auto& [s, e] : out) {
                chunk += "id: " + std::to_string(s) + "\ndata: " + e.dump() + "\n\n";
                *last = s;
            }
            return sink.write(chunk.data(), chunk.size());
        });
    });

    const std::string p = std::to_string(o.port);
    // who may use the app: this computer always; other devices on the network only with --lan and the access token
    // (a cookie set by opening the link with ?token=, or an X-Kestrel-Token header). Writes must come from this app's
    // own pages (Origin), POST bodies must be JSON, and on this computer the Host must be a local name (DNS
    // rebinding).
    const std::string token = o.lan ? access_token(o.token_file) : "";
    const auto addrs = o.lan ? lan_addresses() : std::vector<std::string>{};
    if (!o.public_hosts.empty() && token.empty())
        throw std::runtime_error("--public-host needs --lan on: a public name is only served with the access token");
    const auto publics = o.public_hosts;
    srv.set_pre_routing_handler([p, token, addrs, publics](const httplib::Request& req, httplib::Response& res) {
        auto deny = [&](const char* why) {
            res.status = 403;
            res.set_content(std::string(R"({"error":"refused: )") + why + "\"}", "application/json");
            return httplib::Server::HandlerResponse::Handled;
        };
        auto host = req.get_header_value("Host");
        bool loopback = req.remote_addr == "127.0.0.1" || req.remote_addr == "::1";
        bool local_host = host == "127.0.0.1:" + p || host == "localhost:" + p;
        for (auto& ip : addrs) local_host = local_host || host == ip + ":" + p;
        const bool public_host = std::find(publics.begin(), publics.end(), host) != publics.end();
        if (!local_host && !public_host) return deny("unknown host name");
        if (!loopback || public_host) {  // a public name always needs the token, even when the proxy is on this computer
            if (token.empty()) return deny("this app accepts requests from this computer only");
            std::string got = req.get_header_value("X-Kestrel-Token");
            if (got.empty() && req.has_param("token")) got = req.get_param_value("token");
            if (got.empty()) {
                auto c = req.get_header_value("Cookie");
                auto k = c.find("kestrel_token=");
                if (k != std::string::npos) got = c.substr(k + 14, c.find(';', k) == std::string::npos ? std::string::npos : c.find(';', k) - k - 14);
            }
            if (!same_secret(got, token)) return deny("this device needs the access link (with its token)");
            if (req.has_param("token")) {  // remember the device, and drop the token from the address bar
                res.set_header("Set-Cookie", "kestrel_token=" + token + "; Path=/; HttpOnly; SameSite=Strict; Max-Age=31536000" +
                                                  std::string(public_host ? "; Secure" : ""));
                res.set_redirect(req.path);
                return httplib::Server::HandlerResponse::Handled;
            }
        }
        bool write = req.method != "GET" && req.method != "HEAD";
        auto origin = req.get_header_value("Origin");
        if (write && !origin.empty() && origin != (public_host ? "https://" : "http://") + host)
            return deny("cross-site request");
        if (req.method == "POST" && req.get_header_value("Content-Type").rfind("application/json", 0) != 0)
            return deny("JSON bodies only");
        return httplib::Server::HandlerResponse::Unhandled;
    });
    srv.Get("/v1/network", [&, token, addrs, publics](const httplib::Request& req, httplib::Response& res) {
        bool loopback = req.remote_addr == "127.0.0.1" || req.remote_addr == "::1";
        const bool via_public = std::find(publics.begin(), publics.end(), req.get_header_value("Host")) != publics.end();
        json urls = json::array();
        if (loopback && !via_public)  // the access links are shown on this computer only (not through a proxy here)
            for (auto& ip : addrs) urls.push_back("http://" + ip + ":" + std::to_string(o.port) + "/?token=" + token);
        reply(res, {{"lan", !token.empty()}, {"links", urls}});
    });
    if (!o.assets.empty()) srv.set_mount_point("/assets", o.assets);
    if (!o.web.empty()) srv.set_mount_point("/", o.web);
    srv.new_task_queue = [] { return new httplib::ThreadPool(16); };

    std::signal(SIGINT, on_signal);
    std::signal(SIGTERM, on_signal);
    const std::string url = "http://127.0.0.1:" + std::to_string(o.port) + "/";
    // loopback only: reach it from elsewhere through an SSH tunnel
    {  // one Kestrel per port: if it is already running, open it instead
        httplib::Client c("127.0.0.1", o.port);
        c.set_connection_timeout(1);
        c.set_read_timeout(5);  // another program on the port may never answer (httplib waits 300 s by default)
        auto r = c.Get("/v1/health");
        if (r && r->status == 200 && r->body.find("\"version\"") != std::string::npos) {
            std::printf("kestreld is already running: %s\n", url.c_str());
            if (o.open_browser) open_url(url);
            return 0;
        }
    }
    srv.set_socket_options([](socket_t sock) {  // no port sharing: a second server must fail to bind
        int yes = 1;
#ifdef _WIN32
        setsockopt(sock, SOL_SOCKET, SO_EXCLUSIVEADDRUSE, reinterpret_cast<const char*>(&yes), sizeof yes);
#else
        setsockopt(sock, SOL_SOCKET, SO_REUSEADDR, &yes, sizeof yes);
#endif
    });
    if (!srv.bind_to_port(o.lan ? "0.0.0.0" : "127.0.0.1", o.port))
        throw std::runtime_error("port " + std::to_string(o.port) + " is in use by another program");
    FILE* out = o.quiet ? stderr : stdout;
    std::fprintf(out, "kestreld %s: %s  (Ctrl-C to stop)\n", VERSION, url.c_str());
    auto gateways_quit = std::make_shared<std::atomic<bool>>(false);
    if (o.ws_port) start_websocket(o.port, o.ws_port, gateways_quit), std::fprintf(out, "  WebSocket ws://127.0.0.1:%d/\n", o.ws_port);
    if (o.tcp_port) start_tcp(o.port, o.tcp_port, gateways_quit), std::fprintf(out, "  TCP 127.0.0.1:%d (JSON-RPC, a line each)\n", o.tcp_port);
    if (!pack_problem.empty()) std::fprintf(out, "  note: %s; heads-up tables are unavailable\n", pack_problem.c_str());
    if (o.lan) {
        std::fprintf(out, "  on your network (open once per device; the link carries the access token):\n");
        for (auto& ip : addrs) std::fprintf(out, "    http://%s:%d/?token=%s\n", ip.c_str(), o.port, token.c_str());
    }
    std::fflush(out);
    if (o.open_browser) open_url(url);
    bool ok = srv.listen_after_bind();
    opponents.flush();
    hub.quit = true;
    *gateways_quit = true;
    hub.cv.notify_all();
    std::vector<std::shared_ptr<TableRun>> ts;
    {
        std::lock_guard<std::mutex> lk(hub.mu);
        for (auto& [id, t] : hub.tables) t->stop = true, t->wait_cv.notify_all(), ts.push_back(t);
    }
    std::printf("kestreld: finishing the hands in play\n");
    for (auto& t : ts)
        if (t->th.joinable()) t->th.join();
    g_hub = nullptr, g_srv = nullptr;  // a later signal must not reach this hub and server, which end with this call
    return ok ? 0 : 1;
}

}
