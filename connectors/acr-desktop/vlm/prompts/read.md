# Read prompt pack

Prompts the VLM reader asks per frame. Each `## key` body is the question; `{who}` is filled
with the seat description. `text_template` wraps every question (`{q}`). Edit the wording to
retune reading without touching code. Keys consumed by `vlm_core.read`: stack, bet, fold, pot,
button, board, hole. `text_template` is consumed by the sidecar.

## stack
This is a close-up of ONE poker seat. Read the player's chip stack: the dollar amount printed directly under the player's name, OR directly under the word FOLD if the seat shows FOLD. Reply with only the amount like $1.98, or 'none' if not visible.

## bet
Read the BET amount of chips on the felt directly in front of {who} (NOT their stack under the name). Reply with only the amount like $0.02, or 'none' if there is no bet.

## fold
This is a close-up of ONE poker seat. Does it show the word FOLD, meaning the player folded this hand? Begin your one-sentence answer with Yes or No.

## pot
Read the total pot amount shown near the word 'Total' in the center of this poker table. Reply with only the dollar amount like $0.05.

## button
Which seat has the white circular dealer button (a disc marked D) next to it? Answer with EXACTLY ONE of: bottom-left, bottom-center, center-right, top-center, top-right, far-left.

## board
These may be poker community cards, left to right. List each as rank+suit like Th 6h 8d (h=hearts d=diamonds c=clubs s=spades, red=hearts/diamonds, black=clubs/spades). If there are no cards, reply exactly: none.

## hole
These may be a player's two face-up hole cards. List each as rank+suit like Ah Kd. If there are no face-up cards, reply exactly: none.

## text_template
Look at this screenshot. {q} Answer in one short sentence.
