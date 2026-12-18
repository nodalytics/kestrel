// A practice tournament: a final table played out by a 9-max tournament network in every seat, to watch it decide, or
// by several networks against each other (a lineup: one network a seat, the seats named after their models).
// Stacks carry over, the button moves, blinds rise every few hands, busted players finish in places with
// final-table payouts, and every hand is played with the ICM features the network was trained on.
#pragma once
#include <functional>
#include <stdexcept>
#include <random>
#include <string>
#include <vector>

#include <nlohmann/json.hpp>

#include "kestrel/net.hpp"

namespace kestrel {

// position names by Kestrel seat for n players (0 small blind, 1 big blind, the last seat the button)
std::vector<std::string> position_names(int n);
// chips as big blinds, "2.5" or "3"
std::string bb_str(double chips);

struct PracticeConfig {
    int players = 9;                 // 2..9 at the start
    double avg_bb = 20;              // starting average stack, big blinds
    double spread = 0.5;             // stacks vary log-uniformly within avg x e^(+-spread)
    int hands_per_level = 15;        // blinds rise by level_factor every this many hands
    double level_factor = 1.25;
    std::vector<double> payouts{0.30, 0.20, 0.145, 0.105, 0.08, 0.065, 0.05, 0.035, 0.02};
    uint64_t seed = 1;
    bool human = false;  // one model: the first player is the user ("You"); the model plays the others, and hides its
                         // cards. A lineup sets it from its seats
    std::string human_name = "You";  // the user's seat's name, saved with every hand (a player's own sessions)
    double bounty = 0;   // progressive knockouts: this share of the prize money is bounties (a PKO model only)
};

// one seat of a lineup: who plays it (the model's name, shown and scored) and with which network; no network: the
// user's seat ("You", at most one), advised by the table's first model
struct PracticeSeat {
    std::string model;
    const Net* net = nullptr;
};

// why two networks cannot share a practice table ("" if they can): the same rules (ante, open limps), both tournament
// networks, and bounties for both or neither. Bet menus may differ: each seat plays its own
std::string practice_mismatch(const NetInfo& a, const NetInfo& b);

class PracticeTournament {
  public:
    PracticeTournament(const Net& net, const PracticeConfig& c, std::string label);
    // a lineup: seat k (of cfg.players, in order round the table) is played by lineup[k % lineup.size()]. A model that
    // holds several seats has them numbered ("nm25 #2"); standings carry each seat's model ("You" for the user)
    PracticeTournament(const std::vector<PracticeSeat>& lineup, const PracticeConfig& c);
    bool over() const;
    // plays one hand; emit sees {"type": "practice_decision" | "practice_hand", ...}. With a human seat, ask gets
    // {"type": "practice_your_turn", ...} and returns the chosen action slot (-1: the session is stopping)
    void play_hand(const std::function<void(const nlohmann::json&)>& emit,
                   const std::function<int(const nlohmann::json&)>& ask = nullptr);
    nlohmann::json standings() const;
    int hands() const { return hands_; }

  private:
    struct Player {
        std::string name;
        std::string model;
        const Net* net = nullptr;
        Menu menu;  // its network's bet menu, set on the table before each of its decisions
        bool human = false;
        int64_t chips = 0;
        int place = 0;      // 0 while playing
        double bounty = 0;  // on this player's head, as a share of the prize money
        double won = 0;     // bounty cash collected
        int64_t post_aggressive = 0, post_calls = 0;  // after the flop: bets and raises / calls (the station read)
        int64_t open_chances = 0, open_bets = 0;  // after the flop, no bet yet on the street: chances / bets (bluffer read)
        int64_t pre_hands = 0, pre_shoves = 0;  // hands it acted in before the flop / moved all in (the shove read)
    };
    const Net& net_;  // the first seat's network: its menu and rules run the table (practice_mismatch keeps them equal)
    PracticeConfig cfg_;
    std::string label_;
    std::vector<Player> players_;
    std::mt19937_64 rng_;
    int button_ = 0, hands_ = 0, level_ = 1;
};

}  // namespace kestrel
