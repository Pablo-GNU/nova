# Built-in avatar source images

Source images for the two built-in nova-control avatars
(see `odd/tasks/phase-1.md` L23/L24):

- **PabloGNU** (`avatar.png`, 1728x2304): the user's portrait, frame-animated.
- **Gentleman** (`gentleman.png`, 2048x2048): the moustache, layer-animated.
  It replaces the generic pixel face.

These are AI-generated, pixel-style images at high resolution. They are not
true pixel grids.

The nova-control phase converts them to true pixel art with a fixed palette
and generates the animation frames (idle, listening, thinking, speaking x4,
happy, error, notify) as described in `docs/design/nova-control.md` §10.
