//! 实体显示名组件。
//!
//! Entity display-name component.
//!
//! 只承载数据（文本与是否常驻显示）；元数据编码由网络域在发送 `AddEntity` /
//! `SetEntityData` 时完成，游戏域从不构造协议字段。
//!
//! Carries data only (text and the always-visible flag); metadata encoding lives
//! in the network domain when it sends `AddEntity` / `SetEntityData`, and the game
//! domain never builds protocol fields.

use sc_ecs::component::Component;

/// 实体显示名（`/summon` 的 nameTag 参数、未来的命名牌）。
///
/// 不复用 `sc_utils::components::DisplayName`：那是**玩家**的登录名，按名查找玩家
/// 的逻辑会遍历它（`sc_network` 的 `find_player_by_name`），生物挂同一组件会让
/// “按名字找玩家”误命中生物。
///
/// Entity display name (`/summon`'s nameTag argument; future name tags).
///
/// This deliberately does not reuse `sc_utils::components::DisplayName`: that is
/// the **player** login name, and name lookup iterates it
/// (`find_player_by_name` in `sc_network`), so tagging a mob with it would make
/// "find a player by name" match the mob instead.
#[derive(Component, Clone, Debug, Default, PartialEq, Eq)]
pub struct EntityNameTag {
    /// 显示文本；空串等价于“无显示名”。
    ///
    /// Display text; an empty string means "no name tag".
    pub text: String,
    /// 是否常驻显示（默认仅在视野内/注视时显示）。
    ///
    /// Whether the tag stays visible (by default it shows in view/when looked at).
    pub always_visible: bool,
}

impl EntityNameTag {
    /// 以文本构造一个常驻显示的显示名。
    ///
    /// Builds an always-visible name tag from a text.
    pub fn always_visible(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            always_visible: true,
        }
    }
}
