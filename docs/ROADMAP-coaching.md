# Coaching: what comes after annotations (V1)

V1 (shipped): arrow, line, rectangle, triangle, circle, freehand stroke, text on the image (1.4.2), laser pointer, 4 colors, undo / erase, drawings attached to a moment, markers on the timeline, sent to the player in Coach mode.

## V2: commenting, not just drawing

Proposed order: from most to least useful for a review.

1. **Notes on the timeline**
   - A written comment at a given moment ("14:32 — no vision before moving up"), with a marker on the timeline and a list in the player to jump from one note to the next.
   - Player side: a "3 new notes from the coach" counter on the thumbnail and a read / unread state.
   - Technical: new shape `Note { text }` (text limited to 500 characters, validated like the other shapes), which goes through the same `Annotate`. No new network message.
2. ~~**Text on the image**~~: shipped in 1.4.2 (`Shape::Text`).
3. **Highlighter**
   - Wide semi-transparent stroke, to circle an area of the minimap or a lane.
   - Technical: `Shape::Pen` with a width, or a dedicated variant.
4. **Vision markers**
   - Ward and control ward icons to place on the minimap.
   - Technical: `Shape::Icon { kind, at }`, with vector-drawn icons (no Riot images).
5. **Sharing a review**
   - Export a video with its annotations burned in: FFmpeg `overlay` of PNG images generated per moment.
   - Useful for Discord or YouTube.

Compatibility: new shapes arrive as new variants of `Shape`. A player on V1 rejects an unknown shape ("Unreadable message"), and the coach is shown "update Capture Lite". Nothing else to plan for.

## Watching together live (shipped in 1.5.0)

Goal: the coach and the player watch the same video at the same time during a voice call (Discord), and each one sees what the other does.

**What is synchronized:**

- open video, play / pause, position;
- the other person's laser pointer and cursor, shown in real time;
- drawings (already handled by V1, to be broadcast to the other person right away).

**Technical:**

- **Channel (as shipped).** Coach → player: one `Request::Live { m }` request per message. Player → coach: one unidirectional QUIC stream per message. `LiveMsg` messages: `Start`, `Accepted`, `Refused`, `State { seq, at, paused, hb }` (at most ~8 per second, reminder from the coach every 2 s during playback), `Pointer { seq, p, laser }` (20 per second at most), `Annot` / `Unannot` (the player's drawings), `Stop`. The `seq` numbers discard messages that arrive out of order.
- **Relation to iroh.** The connection already exists, nothing to change on the iroh side.
- **Clock.** Whoever acts sends the position; the other one resyncs if the gap exceeds 0.3 s. No shared clock.
- **Player side.** The player plays their file locally; the coach plays through the proxy. The coach may therefore load more slowly: playback starts once both have reported "ready".
- **Who drives.** Both drive at the same time, with no request and no "Take control" button: the player can pause, seek or draw whenever they want.
  - **Conflicts.** The coach always has priority. If both act almost at the same time (less than 1 s apart), the coach's action wins and the player's is undone on both sides.
  - **Technical rule.** Each action carries its author and an increasing number. A player action that arrives right after a coach action is ignored.
  - **Drawings and laser.** No conflict: they add up.
- **Interface.**
  - "Watch together" button on a remote video, then a request on the player's side with Accept / Refuse.
  - "Live with X" banner and the other person's cursor shown with their name.

**Out of scope for this step:** voice in the app (Discord already does it) and screen sharing.

## Later

- **Reduced quality for the coach.** On-the-fly NVENC transcoding on the player's side when their upload is too slow.
- **Self-hosted relay.** An `iroh-relay` of our own, if the public relays are too slow.
- **Several players per coach.** A "team" view with everyone's latest games.
