//! 站立横幅朝向处理器（`ground_sign_direction`: 0-15）。
//!
//! Standing-banner facing handler (`ground_sign_direction`: 0-15).

use super::facing_rule;

facing_rule!(
    /// 尝试应用横幅 16 向朝向：由偏航角换算。
    ///
    /// Applies the banner's 16-way facing: derived from the yaw angle.
    try_apply,
    "ground_sign_direction",
    |m, ctx| {
        m.set_typed_numeric("ground_sign_direction", ctx.sign_direction());
    }
);
