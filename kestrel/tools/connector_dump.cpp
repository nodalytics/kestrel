// The C++ side of the Rust port's connector-file checks (kestrel/rust/src/bin/connector_check.rs): load_connector on
// every file tools/connector_cases.py wrote, the folder as a whole, render() on its templates, and installing and
// removing connectors in an empty folder.
//   kestrel_connector_dump --cases CASES_DIR --dir EMPTY_DIR --dump OUT.json   (run with KESTREL_T set)
#include <algorithm>
#include <cstdio>
#include <filesystem>
#include <fstream>
#include <map>
#include <sstream>
#include <string>
#include <vector>

#include <nlohmann/json.hpp>

#include "kestrel/connector.hpp"

using namespace kestrel;

namespace {

json spec_json(const ConnectorSpec& c) {
    return {{"name", c.name}, {"codec", c.codec}, {"path", c.path}, {"raw", c.raw}, {"variant", c.variant},
            {"players", c.players}, {"big", c.big}, {"stack", c.stack}, {"env", c.env}, {"hosts", c.hosts}};
}

std::string slurp(const std::string& p) {
    std::ifstream f(p);
    std::stringstream s;
    s << f.rdbuf();
    return s.str();
}

}  // namespace

int main(int argc, char** argv) {
    std::string cases, dir, out;
    for (int i = 1; i + 1 < argc; i += 2) {
        const std::string k = argv[i];
        if (k == "--cases") cases = argv[i + 1];
        else if (k == "--dir") dir = argv[i + 1];
        else if (k == "--dump") out = argv[i + 1];
    }
    if (cases.empty() || dir.empty() || out.empty()) {
        std::fprintf(stderr, "usage: kestrel_connector_dump --cases CASES_DIR --dir EMPTY_DIR --dump OUT.json\n");
        return 2;
    }
    const std::string files = cases + "/files";
    json o;
    std::vector<std::string> names;
    for (auto& e : std::filesystem::directory_iterator(files)) names.push_back(e.path().filename().string());
    std::sort(names.begin(), names.end());
    for (auto& n : names) {
        try {
            o["load"][n] = spec_json(load_connector(files + "/" + n));
        } catch (const std::exception& x) {
            o["load"][n] = {{"error", x.what()}};
        }
    }
    std::vector<std::string> errs;
    json all = json::array();
    for (auto& c : load_connectors(files, &errs)) all.push_back({c.name, c.path});
    std::sort(errs.begin(), errs.end());
    o["folder"] = all;
    o["folder_errors"] = errs;
    o["folder_missing"] = load_connectors(files + "/none").size();

    std::ifstream rf(cases + "/render.json");
    const json r = json::parse(rf);
    json rr = json::array();
    for (auto& vs : r["vars"]) {
        const auto vars = vs.get<std::map<std::string, std::string>>();
        for (auto& t : r["templates"]) {
            try {
                rr.push_back({{"ok", render(t, vars)}});
            } catch (const std::exception& x) {
                rr.push_back({{"error", x.what()}});
            }
        }
    }
    o["render"] = rr;

    json steps = json::array();
    auto install = [&](const std::string& text, const std::vector<std::string>& taken, bool replace) {
        try {
            steps.push_back({{"ok", spec_json(install_connector(text, dir, taken, replace))}});
        } catch (const std::exception& x) {
            steps.push_back({{"error", x.what()}});
        }
    };
    const std::string first = slurp(files + "/" + names[0]);
    install(first, {}, false);
    install(first, {}, false);
    install(first, {}, true);
    install(first, {"openpoker"}, true);
    for (auto& n : names)
        if (n.find("drop-name") != std::string::npos || n.find("drop-codec") != std::string::npos ||
            n.find("name-bad") != std::string::npos || n == "plain.json" || n.find("bad-syntax") != std::string::npos ||
            n.find("min.yml") != std::string::npos || n.find("empty.yaml") != std::string::npos)
            install(slurp(files + "/" + n), {}, false);
    install(std::string(256 * 1024 + 1, 'x'), {}, false);
    steps.push_back({{"removed", remove_connector("openpoker", dir)}});
    steps.push_back({{"removed", remove_connector("openpoker", dir)}});
    steps.push_back({{"removed", remove_connector("nobody", dir)}});
    json left = json::array();
    for (auto& c : load_connectors(dir)) left.push_back(spec_json(c));
    steps.push_back({{"left", left}});
    o["install"] = steps;
    std::ofstream(out) << o.dump();
    return 0;
}
