// A spot at any 2-9 handed table, described the way a platform sees it, replayed into Kestrel's table so a 9-max
// network can decide: seats placed by position from the button, chips rescaled to Kestrel's big blind, every bet
// replayed at its own size (the network reads the table state, so any size works), and the answer turned back into
// the platform's chips.
#pragma once
#include <array>
#include <map>
#include <cmath>
#include <string>
#include <vector>

#include <nlohmann/json.hpp>

#include "kestrel/net.hpp"
#include "kestrel/ninemax_search.hpp"

namespace kestrel {

struct NMPlayer {
    std::string id;
    double stack = 0;  // chips at the start of the hand, before blinds and antes
    double bounty = 0;  // knockout tournaments: the bounty on this player's head, in the same money as payouts
};

struct NMAction {
    std::string player;
    int street = -1;   // 0 pre-flop .. 3 river; checked against the replay when given
    std::string kind;  // fold, check, call, bet, raise, allin
    double to = 0;     // bet, raise, allin: the player's total on this street after the action (platform chips)
    double add = -1;   // or the chips the action put in (platforms that report that instead); -1: not given
    double left = -1;  // or the player's stack after the action; -1: not given
};

struct NMSpot {
    std::vector<NMPlayer> players;  // seated players, in seat order (clockwise)
    std::string button, me;
    double sb = 0, bb = 0, ante = 0;  // ante: a big-blind ante (posted by the big blind)
    bool ante_each = false;           // the ante is posted by every player instead
    std::array<std::string, 2> hole;
    std::vector<std::string> board;
    std::vector<NMAction> actions;    // the hand so far, in order
    std::vector<double> payouts;      // prize shares for places 1..; empty: chips (winner takes all). With bounties,
                                      // payouts and bounties are in the same money and are scaled together
    // a multi-table tournament (2026-12-02): the rest of the field, for ICM over it (icm.hpp field_icm). payouts are
    // then the field's ladder, places 1.. (any length). Either every remaining player's stack (this table's
    // included), or how many are left with their average stack (or neither: the others at this table's average).
    // With players_left at most this table's players and no field_stacks, the table is the field.
    int players_left = 0;
    std::vector<double> field_stacks;
    double average_stack = 0;

    // safe exploitation (search's exploit_weight > 0): how each opponent plays, by player id (opponent_tilt, from its
    // profile); players not here are played as the network
    std::map<std::string, OpponentTilt> tilts;
    // each opponent's estimated pre-flop shove rate (play_rules.hpp shove_rate), by player id: facing an all-in from a
    // player read as an over-shover, Kestrel calls by the measured threshold (apply_shove_read)
    std::map<std::string, double> shove_rates;
    // each opponent's estimated postflop aggression (play_rules.hpp postflop_aggression), by player id: after the flop
    // with a player read as a calling station in the hand, Kestrel bets its value big and stops bluffing
    std::map<std::string, double> aggression;
    // each opponent's estimated rate of betting first after the flop (play_rules.hpp open_bet_rate), by player id:
    // facing a bet from a player read as an over-bluffer, Kestrel calls instead of folding with 0.50 or more
    std::map<std::string, double> open_bet;

    static NMSpot from_json(const nlohmann::json& j);
};

struct NMOption {
    std::string action;  // fold, check, call, raise, allin
    double to = 0;       // the player's street total after the move (platform chips)
    double add = 0;      // the chips it puts in now
    double prob = 0;
    int slot = 0;
    std::string label;  // "raise to 6 bb", in big blinds
    double q = std::nan("");  // searched: the move's value in big blinds (ICM equity)
};

struct NMAdvice {
    std::vector<NMOption> options;
    double value_bb = 0;
    int translated = 0;  // bets and raises replayed at a size the network's menu does not have
    bool station_read = false;  // the move was changed by a calling station's read (apply_station_read)
    bool bluffer_read = false;  // a fold became a call against an over-bluffer (apply_bluffer_read)
    int field_players = 0;              // a multi-table tournament: the players left in the field (else 0)
    std::vector<double> field_equity;   // and each Kestrel seat's expected prize over the field (in the ladder's money)
    int mined_rules = 0;  // how many of the model's mined rules matched this spot (play_rules.hpp apply_mined_rules)
    bool shove_read = false;  // the move answers an all-in from a player read as an over-shover (apply_shove_read)
    bool searched = false;  // the advice came from search (a SearchConfig was given and the spot qualifies)
    int samples = 0;
    double ess = 0;      // search: the effective number of deals after weighting by the opponents' actions
    bool ess_fallback = false;  // search: the ESS was below the floor, so the options are the network's own policy
    std::string error;   // set when the spot could not be replayed
    std::vector<float> embedding;  // the spot as the network sees it (kEmbedDim numbers, length 1): for similar spots
    nlohmann::json view;  // the table as replayed: seats, positions, stacks and the pot in big blinds, the hand's log
    nlohmann::json to_json() const;
};

// search: when given, search at decision time (ninemax_search.hpp) before the flop and in pots of at most three
// players after it, as tested; elsewhere, and without it, the network's own policy
NMAdvice ninemax_decide(const Net& net, const NMSpot& spot, const SearchConfig* search = nullptr);

}  // namespace kestrel
