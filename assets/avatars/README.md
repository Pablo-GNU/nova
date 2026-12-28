# Built-in avatar source images

Source images for the two built-in nova-control avatars:

- **PabloGNU** (`avatar.png`, 1728x2304): the hooded portrait, frame-animated.
- **Gentleman** (`gentleman.png`, 2048x2048): the moustache, layer-animated.
  It replaces the generic pixel face.

These pixel-style images were AI-generated for Nova at the owner's request and are
licensed under the repository's [MIT license](../../LICENSE). They are high-resolution
images, not true pixel grids.

The nova-control phase converts them to true pixel art with a fixed palette
and generates the animation frames (idle, listening, thinking, speaking x4,
happy, error, notify) as described in `docs/design/nova-control.md` §10.
