// What the other players at Kestrel's tables do together: soft play between partners (collusion), from the
// whole-table records Kestrel keeps of every 9-max hand (kestrel.db, each hand's "table"). A port of
// research/scripts/table_analysis.py's soft_play, checked against it on planted and null lineups of the test platform
// (docs/design.md, "Collusion").
#pragma once
#include <string>
#include <vector>

#include <nlohmann/json.hpp>

namespace kestrel {

struct SoftPlayPair {
    std::string a, b;
    double aggression = 0, aggression_expected = 0;  // bets and raises after the flop with the partner in the pot
    double fold = 0, fold_expected = 0;              // folds facing the partner's bet after the flop
    int n = 0, nf = 0;                               // spots of each kind, both directions
    double z_aggression = 0, z_fold = 0;             // the weaker direction's leftover after the main effects
    double p = 1, holm = 1;                          // one-sided p of the pair, and Holm-corrected over all pairs
};

// Does A treat B differently from how A treats everyone and how everyone treats B? For every pair: A's bets and
// raises after the flop with B still in, and A's folds facing B's bet, against logistic main effects (A's own style,
// everyone's play against B). Soft play is what is left, required in both directions (fewer bets into the partner, or
// more folds to the partner's bets); the weaker direction scores the pair. tables: each hand's "table" record in the
// order played; me: Kestrel's own name there (left out). Sorted most suspicious first.
std::vector<SoftPlayPair> soft_play(const std::vector<nlohmann::json>& tables, const std::string& me);

nlohmann::json to_json(const std::vector<SoftPlayPair>& pairs, double alpha = 0.05);

}  // namespace kestrel
