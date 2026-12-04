//! 方块能力位判定：把「注册表 + 稠密位表」的查表与语义谓词收敛到一处。
//!
//! Block capability predicates: centralizes the
//! `(BlockStateRegistry, BlockComponentFlags)` lookup and its semantic
//! predicates.
//!
//! 能力位表是数据驱动的（由方块 JSON 构建），调用方不应各自重复
//! `is_empty` / `by_runtime_id` / 多个 `has` 的组合。本模块返回
//! `Option<bool>`：`None` 表示**能力数据不可用**（空表或状态未注册），
//! 由调用方决定回退语义（拒绝、按名称表判断或按实心处理）。
//!
//! The capability table is data-driven (built from block JSON), so callers
//! must not repeat the `is_empty` / `by_runtime_id` / multi-`has` dance. Every
//! predicate returns `Option<bool>`: `None` means **capability data is
//! unavailable** (empty table or unregistered state), and the caller owns the
//! fallback policy (deny, name-table lookup, or treat as solid).

use sc_block::registry::BlockStateRegistry;
use sc_block::state::{flags, BlockComponentFlags, BlockStateId};
use sc_ecs::world::World;
use sc_world::chunk::BlockRuntimeId;

/// 只读能力视图（借用注册表与位表）。
///
/// Read-only capability view borrowing the registry and the bit table.
#[derive(Clone, Copy)]
pub struct BlockCapabilities<'a> {
    registry: &'a BlockStateRegistry,
    flags: &'a BlockComponentFlags,
}

impl<'a> BlockCapabilities<'a> {
    /// 由显式借用构造。
    ///
    /// Builds from explicit borrows.
    pub fn new(registry: &'a BlockStateRegistry, flags: &'a BlockComponentFlags) -> Self {
        Self { registry, flags }
    }

    /// 状态的稠密 id；未注册或位表为空时返回 `None`。
    ///
    /// Dense state id, or `None` when unregistered or the table is empty.
    #[inline]
    pub fn dense(&self, state: BlockRuntimeId) -> Option<BlockStateId> {
        if self.flags.is_empty() {
            return None;
        }
        self.registry.by_runtime_id(state)
    }

    /// 查询单个能力位；数据不可用时返回 `None`。
    ///
    /// Queries one capability bit; `None` when data is unavailable.
    #[inline]
    pub fn has(&self, state: BlockRuntimeId, bit: u64) -> Option<bool> {
        self.dense(state).map(|dense| self.flags.has(dense, bit))
    }

    /// 是否为空气状态（按 `IS_AIR` 位）。
    ///
    /// Whether the state is air (via the `IS_AIR` bit).
    #[inline]
    pub fn is_air(&self, state: BlockRuntimeId) -> Option<bool> {
        self.has(state, flags::IS_AIR)
    }

    /// 是否为液体状态。
    ///
    /// Whether the state is a liquid.
    #[inline]
    pub fn is_liquid(&self, state: BlockRuntimeId) -> Option<bool> {
        self.has(state, flags::LIQUID)
    }

    /// 是否可被替换（空气、可替换方块或液体）。
    ///
    /// Whether the state is replaceable (air, replaceable block or liquid).
    #[inline]
    pub fn is_replaceable(&self, state: BlockRuntimeId) -> Option<bool> {
        Some(self.is_air(state)? || self.has(state, flags::REPLACEABLE)? || self.is_liquid(state)?)
    }

    /// 是否为**非液体**的可替换方块（不含空气与液体）。
    ///
    /// Whether the state is a **non-liquid** replaceable block (excluding air
    /// and liquids).
    #[inline]
    pub fn is_replaceable_non_liquid(&self, state: BlockRuntimeId) -> Option<bool> {
        Some(
            self.has(state, flags::REPLACEABLE)?
                && !self.is_air(state)?
                && !self.is_liquid(state)?,
        )
    }

    /// 放置能否覆盖该状态：空气恒可；可替换方块在允许替换液体时可覆盖液体；
    /// 纯液体仅在允许时覆盖。
    ///
    /// Whether a placement may overwrite the state: air always; replaceable
    /// blocks may overwrite liquids when allowed; pure liquids only when
    /// allowed.
    #[inline]
    pub fn can_replace_with_placement(
        &self,
        state: BlockRuntimeId,
        allow_liquid: bool,
    ) -> Option<bool> {
        if self.is_air(state)? {
            return Some(true);
        }
        let liquid = self.is_liquid(state)?;
        if self.has(state, flags::REPLACEABLE)? {
            return Some(!liquid || allow_liquid);
        }
        Some(liquid && allow_liquid)
    }

    /// 是否为碰撞实心：非空气、非液体、非无碰撞、非可替换。
    ///
    /// Whether the state blocks movement: not air, liquid, no-collision or
    /// replaceable.
    #[inline]
    pub fn is_solid_collision(&self, state: BlockRuntimeId) -> Option<bool> {
        Some(
            !self.is_air(state)?
                && !self.is_liquid(state)?
                && !self.has(state, flags::NO_COLLISION)?
                && !self.has(state, flags::REPLACEABLE)?,
        )
    }

    /// 是否为不透明实心（`SOLID` 且非透明、非空气、非液体、非无碰撞）。
    ///
    /// Whether the state is opaque-solid (`SOLID`, not transparent, air,
    /// liquid or no-collision).
    #[inline]
    pub fn is_opaque_solid(&self, state: BlockRuntimeId) -> Option<bool> {
        Some(
            self.has(state, flags::SOLID)?
                && !self.has(state, flags::TRANSPARENT)?
                && !self.is_air(state)?
                && !self.is_liquid(state)?
                && !self.has(state, flags::NO_COLLISION)?,
        )
    }

    /// 是否为带 `SOLID` 位的非液体方块。
    ///
    /// Whether the state has the `SOLID` bit and is not a liquid.
    #[inline]
    pub fn is_solid_non_liquid(&self, state: BlockRuntimeId) -> Option<bool> {
        Some(self.has(state, flags::SOLID)? && !self.is_liquid(state)?)
    }
}

/// 在持有两个资源读守卫的作用域内执行能力判定；任一资源缺失时返回 `None`。
///
/// Runs a capability query while holding both resource read guards; returns
/// `None` when either resource is missing.
///
/// 守卫不逃逸闭包，避免把资源读锁带到调用方的作用域。
/// The guards never escape the closure, so no resource read lock leaks into
/// the caller's scope.
#[inline]
pub fn with_block_capabilities<R>(
    world: &World,
    f: impl FnOnce(BlockCapabilities<'_>) -> R,
) -> Option<R> {
    let registry = world.get_resource::<BlockStateRegistry>()?;
    let flags = world.get_resource::<BlockComponentFlags>()?;
    Some(f(BlockCapabilities::new(&registry, &flags)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_tables_report_unavailable_instead_of_guessing() {
        let registry = BlockStateRegistry::new();
        let flags = BlockComponentFlags::default();
        let caps = BlockCapabilities::new(&registry, &flags);
        let state = BlockRuntimeId(0);

        assert_eq!(caps.dense(state), None);
        assert_eq!(caps.is_air(state), None);
        assert_eq!(caps.is_liquid(state), None);
        assert_eq!(caps.is_replaceable(state), None);
        assert_eq!(caps.is_replaceable_non_liquid(state), None);
        assert_eq!(caps.is_solid_collision(state), None);
        assert_eq!(caps.is_opaque_solid(state), None);
        assert_eq!(caps.can_replace_with_placement(state, true), None);
    }
}
