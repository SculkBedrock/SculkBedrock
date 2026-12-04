//! 朝向规则宏：消除「属性存在性检查 + 返回 true」的重复骨架。
//!
//! Facing-rule macro: removes the repeated "property-exists check + return
//! true" scaffolding.
//!
//! 每个规则只声明**属性名**与**写入逻辑**；属性不存在时统一返回 `false`，
//! 规则执行完成后统一返回 `true`。规则体可以提前 `return false` 表达额外的
//! 方块名/几何门禁。
//!
//! Each rule declares only its **property name** and **write logic**. A
//! missing property uniformly returns `false`; a completed rule uniformly
//! returns `true`. The body may `return false` early for extra block-name or
//! geometry gates.

macro_rules! facing_rule {
    (
        $(#[$meta:meta])*
        $name:ident, $property:literal, |$m:ident, $ctx:ident| $body:block
    ) => {
        $(#[$meta])*
        pub fn $name(
            $m: &mut $crate::block::facing::modifier::BlockStateModifier,
            $ctx: &$crate::block::facing::context::PlacementContext,
        ) -> bool {
            if !$m.has_property($property) {
                return false;
            }
            $body
            true
        }
    };
}

pub(crate) use facing_rule;
