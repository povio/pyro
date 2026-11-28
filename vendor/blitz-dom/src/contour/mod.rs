//! pyro: the shaped corners of a box (CSS Borders 4 `corner-shape`) as paths: the box's border,
//! padding and content edges that blitz-paint draws, and the float area `shape-outside: <box>`
//! gives (`layout::shape_outside`), which is the same contour.

pub mod contoured;
pub mod non_uniform_radii;

pub use contoured::CornerCurvature;
pub use non_uniform_radii::NonUniformRoundedRectRadii;
