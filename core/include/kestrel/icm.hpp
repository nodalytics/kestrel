#pragma once
#include <cstdint>
#include <vector>

namespace kestrel {

// prize equity from chip stacks (payouts for places 1..). Malmuth-Harville: places from the top, the next one drawn
// in proportion to chips. The networks read this one, as they were trained on it.
std::vector<double> icm(const std::vector<double>& stacks, const std::vector<double>& payouts);
// Malmuth-Weitzman: places from the bottom, the next to bust drawn in proportion to 1/stack (an empty seat or a busted
// player takes the lowest place left). An analysis option only (research/docs/2026-11-15-tournament-equity-models.md)
std::vector<double> icm_mw(const std::vector<double>& stacks, const std::vector<double>& payouts);

std::vector<double> end_stacks(const std::vector<double>& start, const std::vector<double>& payoff);

// One table of a multi-table tournament (2026-12-02). The networks read a table's payouts for places 1..9 and each
// seat's ICM equity; in a field they need the payouts that make the table's own ICM stand in for ICM over the field.
// The field's finishing order is drawn as Malmuth-Harville does (equivalently: each player draws an exponential time
// with rate its stack, and the earliest takes first place); a table player's place in the field is its place among
// the table plus the number of other players who draw earlier, which for a bin of `count` players of stack s is
// Binomial(count, 1 - exp(-t s)). Over `sims` draws:
//   field[i]  seat i's expected prize over the field (ICM over the field, exactly, up to the sampling noise)
//   pay[k]    the expected prize of whoever finishes k-th among the table, minus that of the table's last place,
//             scaled to sum to 1. Under ICM a constant and a scale change no decision, so these are the table's
//             payouts; with no one else left (a final table) they are the ladder itself, shifted and scaled.
// table: the table's stacks (zeros for empty seats); others: every other player's stack; ladder: the prizes for
// places 1.. of the field (any length; places past it pay nothing). Others are put in at most 32 bins by stack.
struct FieldIcm {
    std::vector<double> pay, field;
    double table_floor = 0, table_scale = 1;  // pay[k] = (expected prize of table place k - floor) / scale
};
FieldIcm field_icm(const std::vector<double>& table, const std::vector<double>& others, const std::vector<double>& ladder,
                   int sims = 20000, uint64_t seed = 1);

}
