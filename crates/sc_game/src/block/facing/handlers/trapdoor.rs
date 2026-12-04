//! 活板门朝向处理器（`direction` + `upside_down_bit`）。
//!
//! Trapdoor facing handler (`direction` + `upside_down_bit`).

use super::facing_rule;

fn is_trapdoor(name: &str) -> bool {
    name.contains("trapdoor")
}

facing_rule!(
    /// 尝试应用活板门朝向：EWSN 罗盘序（视线反面）加倒置规则。
    ///
    /// Applies the trapdoor facing: EWSN compass order (opposite of the look) plus the
    /// upside-down rule.
    try_apply,
    "direction",
    |m, ctx| {
        if !is_trapdoor(&m.block_name) {
            return false;
        }
        let trapdoor_dir = ctx.look_face().opposite().as_trapdoor_int();
        m.set_typed_numeric("direction", trapdoor_dir);
        m.apply_upside_down(ctx.is_upside_down());
    }
);
