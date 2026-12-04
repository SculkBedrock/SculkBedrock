//! 各属性朝向处理器模块列表。
//!
//! Per-property facing handler modules.

mod rule;

pub(crate) use rule::facing_rule;

pub mod banner;
pub mod cardinal;
pub mod directional;
pub mod observer;
pub mod pillar;
pub mod stairs;
pub mod torch;
pub mod trapdoor;
