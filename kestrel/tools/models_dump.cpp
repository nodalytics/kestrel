// Model handling for comparing the Rust port with the C++ (kestrel/rust/src/bin/models_check.rs does the same):
//   kestrel_models_dump --plan PLAN.json --dest DIR --dump OUT.json
// PLAN.json (tools/models_fixtures.py): files to hash, folders to list, packages to install into DIR, in order.
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <map>
#include <string>

#include <nlohmann/json.hpp>

#include "kestrel/models.hpp"

using namespace kestrel;
using json = nlohmann::json;

namespace {

// paths relative to root, so two runs in different folders compare
std::string rel(const std::string& p, const std::string& root) {
    return p.rfind(root, 0) == 0 ? "<root>" + p.substr(root.size()) : p;
}

json info(const ModelInfo& m, const std::string& root) {
    return {{"name", m.name}, {"version", m.version}, {"game", m.game}, {"about", m.about}, {"dir", rel(m.dir, root)},
            {"players", m.players}, {"verified", m.verified}, {"problem", rel(m.problem, root)}};
}

}  // namespace

int main(int argc, char** argv) {
    std::map<std::string, std::string> arg;
    for (int k = 1; k + 1 < argc; k += 2) arg[argv[k]] = argv[k + 1];
    if (!arg.count("--plan") || !arg.count("--dest") || !arg.count("--dump")) {
        std::fprintf(stderr, "usage: kestrel_models_dump --plan PLAN.json --dest DIR --dump OUT.json\n");
        return 2;
    }
    json plan = json::parse(std::ifstream(arg["--plan"])), out;
    std::string root = std::filesystem::path(arg["--plan"]).parent_path().string(), dest = arg["--dest"];
    for (auto& f : plan["sha"]) {
        try {
            out["sha"].push_back(sha256_file(f.get<std::string>()));
        } catch (const std::exception& e) {
            out["sha"].push_back({{"throw", rel(e.what(), root)}});
        }
    }
    for (auto& d : plan["list"]) {
        json l = json::array();
        for (auto& m : list_models(d.get<std::string>())) l.push_back(info(m, root));
        out["list"].push_back(l);
    }
    for (auto& p : plan["install"]) {
        try {
            out["install"].push_back(info(install_model(p.get<std::string>(), dest), dest));
        } catch (const std::exception& e) {
            out["install"].push_back({{"throw", rel(e.what(), root)}});
        }
    }
    json after = json::array();
    for (auto& m : list_models(dest)) after.push_back(info(m, dest));
    out["installed"] = after;
    std::ofstream(arg["--dump"]) << out.dump(1) << "\n";
    std::printf("done\n");
    return 0;
}
