//! 连接级 Bedrock 协议版本，用于包编解码时的版本分支选择。
//!
//! Connection-scoped Bedrock protocol version for packet encoding.
//!
//! Packet layouts differ between protocol versions. Every encode and decode
//! branch must use the version negotiated for the connection being served,
//! never a process-wide default. This module carries that version through
//! the synchronous serialize and deserialize sections.

use std::cell::Cell;

use super::ProtocolInfo;

/// Wire-format milestone constants used inside packet serializers/deserializers
/// for threshold checks (`>=`), NOT a closed allowlist of accepted clients.
pub const PROTOCOL_VERSION_1_26_40: u32 = 2168;
pub const PROTOCOL_VERSION_1_26_50: u32 = 2193;
pub const PROTOCOL_VERSION_1_26_60: u32 = 2225;

thread_local! {
    static SCOPED_PROTOCOL_VERSION: Cell<u32> = const { Cell::new(0) };
    static SCOPED_SHIELD_RUNTIME_ID: Cell<Option<u16>> = const { Cell::new(None) };
}

/// 在一次同步编解码区间内固定连接协议版本与盾牌物品运行时 id 的守卫。
///
/// Guard that pins the connection protocol version (and optional shield item
/// runtime id) for one synchronous encode or decode section. Serialization
/// never awaits, so values cannot leak across tasks.
pub struct ProtocolVersionScope {
    previous_version: u32,
    previous_shield: Option<u16>,
}

impl ProtocolVersionScope {
    /// 创建守卫并将线程局部协议版本替换为 `version`。
    ///
    /// Creates the guard and replaces the thread-local protocol version with
    /// `version`.
    ///
    /// - `version`: 要固定的协议版本
    pub fn new(version: u32) -> Self {
        let previous_version = SCOPED_PROTOCOL_VERSION.with(|slot| slot.replace(version));
        let previous_shield = SCOPED_SHIELD_RUNTIME_ID.with(|slot| slot.get());
        Self {
            previous_version,
            previous_shield,
        }
    }

    /// 创建守卫并同时固定协议版本与该连接对应的 `minecraft:shield` 运行时 id。
    pub fn with_shield(version: u32, shield_runtime_id: Option<u16>) -> Self {
        let previous_version = SCOPED_PROTOCOL_VERSION.with(|slot| slot.replace(version));
        let previous_shield = SCOPED_SHIELD_RUNTIME_ID.with(|slot| slot.replace(shield_runtime_id));
        Self {
            previous_version,
            previous_shield,
        }
    }
}

impl Drop for ProtocolVersionScope {
    fn drop(&mut self) {
        SCOPED_PROTOCOL_VERSION.with(|slot| slot.set(self.previous_version));
        SCOPED_SHIELD_RUNTIME_ID.with(|slot| slot.set(self.previous_shield));
    }
}

/// 在固定连接协议版本的前提下执行 `f`。
///
/// Runs `f` with the connection protocol version pinned.
///
/// - `version`: 要固定的协议版本
/// - `f`: 待执行的闭包
pub fn with_protocol_version<R>(version: u32, f: impl FnOnce() -> R) -> R {
    let _scope = ProtocolVersionScope::new(version);
    f()
}

/// 在固定连接协议版本与盾牌运行时 id 的前提下执行 `f`。
///
/// Runs `f` with both the connection protocol version and per-profile shield
/// item runtime id pinned.
pub fn with_protocol_codec_context<R>(
    version: u32,
    shield_runtime_id: Option<u16>,
    f: impl FnOnce() -> R,
) -> R {
    let _scope = ProtocolVersionScope::with_shield(version, shield_runtime_id);
    f()
}

/// 读取当前线程作用域内的连接专属盾牌运行时 id（未设定时返回 `None`）。
pub fn scoped_shield_runtime_id() -> Option<u16> {
    SCOPED_SHIELD_RUNTIME_ID.with(|slot| slot.get())
}

/// 当前正在编解码的包所使用的协议版本。
///
/// Protocol version for the packet currently being encoded or decoded.
///
/// Resolution order: scoped connection version, negotiated range maximum,
/// zero (legacy path). Zero also covers the pre-login phase, where the
/// connection has no version yet and the previous global-max behavior
/// applies unchanged.
pub fn current_protocol_version() -> u32 {
    let scoped = SCOPED_PROTOCOL_VERSION.with(|slot| slot.get());
    if scoped != 0 {
        return scoped;
    }
    ProtocolInfo::global()
        .and_then(|info| info.protocol_versions.get_max_version())
        .unwrap_or(0)
}

/// 当前包所针对的协议版本是否不低于 `version`。
///
/// True when the packet in progress targets at least `version`.
///
/// - `version`: 待比较的协议版本
pub fn protocol_at_least(version: u32) -> bool {
    current_protocol_version() >= version
}
