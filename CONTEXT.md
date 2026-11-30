# Domain Glossary & System Context

## Domain Language

- **Flow**: Google Flow (`flow.google.com`), Google's AI filmmaking studio powered by Omni 1.2 Flash, Veo 3.1 Lite, and Nano Banana image models.
- **Ingredient**: A reference image representing a recurring character, object, or location passed into `Ingredients-to-Video` for visual continuity.
- **Contact Sheet Grid**: A single 1280px composite JPEG of 9 stamped keyframes (`[R1C1] 00:01.2s` .. `[R3C3]`) returned as an MCP `ImageContent` block so coding agents inspect a full clip in ~1.6k vision tokens.
- **Loupe Crop**: A high-FPS, zoomed 2x2 frame strip over a narrow time slice (`[start_s..end_s]`) with optional normalized bounding-box crop (`[x, y, w, h]`).
- **Surgical Trim + Extend**: Keeping the clean `[0.0s..cut_s]` prefix of a generated clip, extracting the last clean frame at `cut_s`, and regenerating only the remainder via Flow `Frames-to-Video` / `Extend`.
- **ChargeState**: Mandatory billing accounting attached to every tool error (`Yes`, `No`, `Maybe`).
- **Session Owner**: The single process holding an exclusive OS advisory lock (`session.lock`) authorized to rotate Google session cookies.
