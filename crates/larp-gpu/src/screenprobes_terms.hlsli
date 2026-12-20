// The probes' light by term (`crate::screenprobes::terms`, LARP_PROBE_TERMS_LOG=1): pasted at the head of the pass's
// text only with the switch, and the trace and the filter gain reads of what they already worked out and stores to
// counters nothing else reads; the light written is the same.
//
// b0's slot 22: 1 on the trace that counts (one a second). In `sky` from T_AT: for each term, the sum over the
// probes inside a room of their mean light per ray from that term (this frame's units, luminance, x T_SCALE, a
// probe's mean held to 50), and the rays that term answered; then the probes counted; then the filter's output the
// same way (the sum of the probes' mean texel, the probes).
// Terms: 0 screen hits, 1 rejected hits refilled, 2 exits to the sky on screen, 3 the world cache's store, 4 the
// probe's own hits' mean (the steady hold), 5 the room's level from the lamps, 6 the room's level from the openings'
// fill, 7 the openings as area lights, 8 the sky term through the grid, 9 anything else.
#define terms_bits unused5
static const uint T_AT = 512;
static const uint T_TERMS = 10;
static const uint T_PROBES = T_AT + 8 * T_TERMS;
static const uint T_FILTER = T_PROBES + 4;
static const float T_SCALE = 8192;
groupshared float t_gs[640];
groupshared uint t_gn[10];
