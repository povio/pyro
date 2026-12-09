# vello_common 0.3.0, patched

The published `vello_common` 0.3.0 crate (crates.io; part of
[linebender/vello](https://github.com/linebender/vello), `sparse_strips/vello_common`),
used through `[patch.crates-io]` in the workspace `Cargo.toml`.
License: MIT OR Apache-2.0, as upstream. `.cargo_vcs_info.json`, `Cargo.toml.orig` and
`.cargo-ok` were left out of the copy.

## The change

`UPSTREAM.patch` is the whole diff:

- **`flatten::Point` in `f64` with uniform `2^-24` px quantization (`src/flatten.rs`)**:
  Upstream converts flattened `kurbo::Point` endpoints to `f32` in surface coordinates,
  losing subpixel precision at `y >= 64` (e.g., `64.7_f32` drops bits so edge coverage flips
  `179 -> 178`, failing WPT `canvas.2d.lang.dynamic.html`). Keeping `Point` in `f64` and
  quantizing finite surface coordinates below `2^28` to multiples of `2^-24` px preserves
  origin-level subpixel accuracy across the entire viewport while snapping `~1e-16`
  transform/trig noise (e.g., `cos(pi/2)`, `sin(pi)`) to exact axis-aligned lines.
- **Consistent `f64` tile assignment & local subtraction (`src/tile.rs`, `src/strip.rs`,
  `src/rect.rs`)**:
  - `Tiles::make_tiles_analytic_aa_impl` (`src/tile.rs`) computes tile intersections and
    row extents in `f64` so tile boundaries never disagree with `strip.rs` near multiples
    of `Tile::WIDTH`/`Tile::HEIGHT` (e.g., `599.999985` vs `600.0` in WPT `blending-002.svg`).
  - `strip.rs` subtracts `(tile_left_x, tile_top_y)` in `f64` before casting to `f32`,
    normalizes `-0.0` in `line_bottom_x - line_top_x`, and handles vertical edges lying on
    the right tile boundary (`p0_x == Tile::WIDTH && p1_x == Tile::WIDTH`) so `0.0 * inf`
    does not turn into `NaN` and drop `accumulated_winding` (WPT `2d.layer.ctm.*`,
    `2d.layer.globalCompositeOperation`).
  - `rect::coverage` (`src/rect.rs`) subtracts tile origin in `f64` before casting to `f32`
    to stay bit-identical with `generate_filled_path` (`rect_fractional_multi_tile` /
    `rect_fractional_exhaustive`).
- **`src/strip_generator.rs`**: regression tests `subpixel_precision_preserved_past_64px` and
  `rotated_axis_aligned_rect_at_tile_boundary_preserves_winding`.
