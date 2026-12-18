#pragma once
#include <cstdint>
#include <optional>
#include <string>
#include <vector>

namespace kestrel {

struct ServeOptions {
    int port = 8790;
    std::string pack;
    std::string models;                     // installed model packages (kestreld models install)
    std::vector<std::string> extra_models;  // more folders of models, e.g. the ones shipped beside the program
    int resolve_iters = 500;
    bool resolve_floor = true;  // the defence floor on kestrel-river's re-solved spots (off: purified re-solve only)
    int search_samples = 1024;  // 9-max search (solvers search, search-robust): deals of the unknown cards a decision
    std::string ts_bin, ts_resources;  // TexasSolver's console_solver and resources/, if installed
    int ts_threads = 8;
    std::optional<uint64_t> salt;  // the heads-up engines' off-tree salt: random unless fixed (to reproduce runs)
    std::vector<std::string> connectors;
    std::string connectors_mine;  // where connectors added from the app go (one of `connectors`); empty: no adding
    // other devices with the access token may add and remove connectors too (--connector-edits token). Off by default:
    // a connector chooses where Kestrel sends its KESTREL_* keys, so it is as trusted as this computer's own files
    bool remote_connector_edits = false;
    std::string web, assets;
    std::string out = "sessions";
    bool open_browser = false;  // open the web app once listening (a double-click start)
    bool lan = false;                      // also listen on the network (0.0.0.0); other devices need the access token. kestreld serve, kestreld start, the app and a double-click turn it on
    int ws_port = 8791, tcp_port = 8792;  // JSON-RPC over WebSocket and TCP (127.0.0.1); 0 turns one off
    bool quiet = false;                    // print nothing on stdout (MCP uses it)
    std::string nine_max_default = "nm51";  // the 9-max model a table plays unless another is chosen
    std::string db;  // the database (kestrel.db): sessions, hands and opponents; empty: files only
    std::string token_file;     // where the access token is kept (created on first use, readable by the user only)
    // domain names it is served under through a proxy or tunnel (kestrel.example.com): a request with that Host is
    // accepted only with the access token (it never comes from this computer), and writes only from https://<name>
    std::vector<std::string> public_hosts;
};

int serve(const ServeOptions& o);

}
