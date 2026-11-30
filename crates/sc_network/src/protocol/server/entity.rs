use sc_binary::interfaces::{Reader, Writer};
use sc_binary::{ByteReader, ByteWriter};
use sc_entity::MinecraftEntityId;
use sc_nbt::network::BedrockNetworkNbt;
use sc_nbt::{NbtValue, SCNBTByteWriter};
use sc_network_macros::MinecraftPacket;
use sc_packloader::definitions::attribute::EntityAttributes;

use super::misc::{write_entity_metadata, EntityMetadataEntry};
use std::io::Error;
use std::sync::Arc;
use log::debug;

/// AvailableEntityIdentifiersPacket：向客户端声明全部可用实体标识。
///
/// AvailableEntityIdentifiersPacket: declares all available entity
/// identifiers to the client.
///
/// 负载为一份 NBT 实体清单，随 StartGame 一同发送。
#[derive(Clone, Debug, MinecraftPacket)]
pub struct AvailableEntityIdentifiers {
    /// 实体标识清单的 NBT 根值。
    ///
    /// NBT root value of the entity identifier list.
    pub nbt: Arc<NbtValue>,
}

impl Writer for AvailableEntityIdentifiers {
    /// 以 Bedrock 网络 NBT 格式写入实体标识清单。
    ///
    /// Writes the entity identifier list using the Bedrock network NBT
    /// format.
    ///
    /// - `buf`: 输出字节写入器
    ///
    /// # Errors
    /// NBT 序列化失败时返回错误。
    fn write(&self, buf: &mut ByteWriter) -> Result<(), Error> {
        buf.write_nbt::<BedrockNetworkNbt>(&self.nbt)?;
        Ok(())
    }
}

impl Reader<AvailableEntityIdentifiers> for AvailableEntityIdentifiers {
    /// 不支持解码：服务端只发送实体标识清单。
    ///
    /// Decoding is unsupported: the server only sends the identifier list.
    ///
    /// # Errors
    /// 始终返回 [`std::io::ErrorKind::Unsupported`] 错误。
    fn read(_buf: &mut ByteReader) -> Result<AvailableEntityIdentifiers, Error> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "entity packet decode is unsupported",
        ))
    }
}

/// UpdateAttributesPacket：同步实体的属性（生命值、移速等）。
///
/// UpdateAttributesPacket: synchronizes entity attributes (health, movement
/// speed, etc.).
#[derive(Clone, Debug, MinecraftPacket)]
pub struct UpdateAttributes {
    /// 目标实体 id。
    ///
    /// Target entity id.
    pub entity_id: MinecraftEntityId,
    /// 属性集合（名称 → 属性句柄）。
    ///
    /// Attribute set (name -> attribute handle).
    pub attributes: EntityAttributes,
    /// 属性同步帧号，客户端用于丢弃过期更新。
    ///
    /// Attribute sync frame; the client drops stale updates.
    pub frame: i64,
}

impl Writer for UpdateAttributes {
    /// 写入属性包体：实体 id、属性表与帧号。
    ///
    /// Writes the attribute packet body: entity id, attribute table and
    /// frame.
    ///
    /// - `buf`: 输出字节写入器
    ///
    /// # Errors
    /// 写入缓冲区失败时返回 IO 错误。
    fn write(&self, buf: &mut ByteWriter) -> Result<(), Error> {
        buf.write_var_u64(self.entity_id.0)?;
        buf.write_var_u32(self.attributes.len() as u32)?;
        for (name, attribute) in self.attributes.iter() {
            let attribute = attribute.read();
            buf.write_f32_le(attribute.min_value)?;
            buf.write_f32_le(attribute.max_value)?;
            buf.write_f32_le(attribute.current_value)?;
            buf.write_f32_le(attribute.default_min_value)?;
            buf.write_f32_le(attribute.default_max_value)?;
            buf.write_f32_le(attribute.default_value)?;
            buf.write_string(&name)?;
            buf.write_var_u32(0)?; // Modifiers (none)
        }
        buf.write_var_u64(self.frame as u64)
    }
}

impl Reader<UpdateAttributes> for UpdateAttributes {
    /// 不支持解码：服务端只发送属性更新。
    ///
    /// Decoding is unsupported: the server only sends attribute updates.
    ///
    /// # Errors
    /// 始终返回 [`std::io::ErrorKind::Unsupported`] 错误。
    fn read(_buf: &mut ByteReader) -> Result<UpdateAttributes, std::io::Error> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "entity packet decode is unsupported",
        ))
    }
}

/// 实体事件 id：与协议 `EntityEventPacket`（ActorEvent）的 `type` 一致。
///
/// Entity event ids, matching the wire `type` of EntityEventPacket
/// (the protocol's newer name is ActorEvent).
pub mod actor_event {
    /// HURT：受伤动画。
    ///
    /// HURT: damage animation.
    pub const HURT: u8 = 2;
    /// DEATH：死亡动画。
    ///
    /// DEATH: death animation.
    pub const DEATH: u8 = 3;
    /// FEED：客户端宣告"这一口已咽下"（进食完成）。`data` 为
    /// `(物品数值 id << 16) | aux`，目标实体即进食者本人。
    ///
    /// FEED: the client declares "this bite is swallowed". `data` packs
    /// `(numeric item id << 16) | aux` and the target entity is the eater.
    pub const FEED: u8 = 57;
    /// UPDATE_STACK_SIZE：物品合并后的堆叠数量同步。
    ///
    /// UPDATE_STACK_SIZE: stack count sync after item merge.
    pub const UPDATE_STACK_SIZE: u8 = 50;
}

/// 把 FEED 的 `data` 拆出物品数值 id（高 16 位）。
///
/// Splits the numeric item id (high 16 bits) out of FEED `data`.
pub const fn feed_item_id(data: i32) -> u16 {
    ((data >> 16) & 0xFFFF) as u16
}

/// EntityEvent（0x1b，协议新名 EntityEvent）：实体动画/事件。
///
/// EntityEvent (0x1b, renamed EntityEvent in newer protocol docs):
/// entity animation and events.
///
/// 布局：varuint64 目标实体运行时 id、u8 事件 id（见 [`actor_event`]）、
/// zigzag varint32 数据、v975 起尾部 `fireAtPosition: option<Vec3f>`（缺失
/// 只写一个 0x00）。**双向包**：服务端用它同步 HURT/DEATH/堆叠数量，客户端用
/// 它上报 FEED（吃完一口）。
#[derive(Clone, Debug, PartialEq, MinecraftPacket)]
pub struct EntityEvent {
    /// 目标实体运行时 id。
    ///
    /// Runtime id of the target entity.
    pub entity_runtime_id: u64,
    /// 事件类型 id，见 [`actor_event`]。
    ///
    /// Event type id, see [`actor_event`].
    pub event_type: u8,
    /// 事件附加数据（zigzag varint32）。
    ///
    /// Extra event data (zigzag varint32).
    pub data: i32,
    /// v975 起的可选投掷起点（雪球/鸡蛋一类才用）。
    ///
    /// Optional fire position since v975 (snowball/egg style events only).
    pub fire_at_position: Option<[f32; 3]>,
}

impl Writer for EntityEvent {
    /// 写入 EntityEvent 包体。
    ///
    /// Writes the EntityEvent body.
    ///
    /// - `buf`: 输出字节写入器
    ///
    /// # Errors
    /// 写入失败时返回 IO 错误。
    fn write(&self, buf: &mut ByteWriter) -> Result<(), Error> {
        buf.write_var_u64(self.entity_runtime_id)?;
        buf.write_u8(self.event_type)?;
        buf.write_var_i32(self.data)?;
        match self.fire_at_position {
            Some([x, y, z]) => {
                buf.write_bool(true)?;
                buf.write_f32_le(x)?;
                buf.write_f32_le(y)?;
                buf.write_f32_le(z)
            }
            // Absent option: a single 0x00 byte.
            None => buf.write_bool(false),
        }
    }
}

impl Reader<EntityEvent> for EntityEvent {
    /// 解码 EntityEvent 包体（客户端上报的 FEED 走这里）。
    ///
    /// Decodes the EntityEvent body (client-reported FEED lands here).
    ///
    /// - `buf`: 输入字节读取器
    ///
    /// # Errors
    /// 缓冲区不足或字段非法时返回 IO 错误。
    fn read(buf: &mut ByteReader) -> Result<EntityEvent, Error> {
        let actor = EntityEvent {
            entity_runtime_id: buf.read_var_u64()?,
            event_type: buf.read_u8()?,
            data: buf.read_var_i32()?,
            fire_at_position: if buf.read_bool()? {
                Some([buf.read_f32_le()?, buf.read_f32_le()?, buf.read_f32_le()?])
            } else {
                None
            },
        };
        debug!("[EntityEvent] >> event_type: {}, fire_at_position: {:?}]", actor.event_type, actor.fire_at_position);
        Ok(actor)
    }
}

/// AddEntity (0x0d)，服务端 → 客户端：生成一个非玩家实体。
///
/// AddEntity (0x0d), server -> client: spawn a non-player entity.
///
/// 命名沿用本仓库既有的 wiki 风格（`AddItemEntity` 0x0f、`RemoveEntity` 0x0e），
/// 上游 Cloudburst 系 codec 里同一个包叫 `AddActorPacket`，其序列化器为
/// `AddActorSerializer_v557`；2168 线格式即由它推导
/// （`.tools/decompiled-bedrock-codec-2/.../v557/serializer/AddActorSerializer_v557.java:19-33`）。
/// v2168 叶子未覆盖该序列化器（`v2168/Bedrock_v2168.java` 的 updateSerializer 列表
/// 里没有 `AddActorPacket`），所以 v557 布局即 2168 布局。
///
/// 两处易踩的坑（都在 writer 里做了注释）：
/// 1. **属性段布局与 `UpdateAttributes`(0x1d) 不同**：`AddEntity` 的属性条目是
///    `名称 + min + current + max`（`AddActorSerializer_v291.writeAttribute`），
///    而 `UpdateAttributes` 是 `min,max,current,default_min,default_max,default,
///    名称 + modifiers`。两者不可共用 writer；
/// 2. **`head_yaw` 与 `body_yaw` 都必须写**：漏掉 `body_yaw` 会让后续字段整体错位。
///
/// Wire layout for 2168 comes from `AddActorSerializer_v557`; the v2168 leaf does
/// not override that serializer, so the v557 layout is the 2168 layout.
///
/// Two traps (both annotated in the writer): the attribute entry layout differs
/// from `UpdateAttributes` (never share a writer), and both `head_yaw` and
/// `body_yaw` must be written or every following field shifts.
#[derive(Clone, Debug, MinecraftPacket)]
pub struct AddEntity {
    /// 实体唯一 id（与运行时 id 同源：`MinecraftEntityId`）。
    ///
    /// Entity unique id (same source as the runtime id: `MinecraftEntityId`).
    pub entity_unique_id: i64,
    /// 实体运行时 id。
    ///
    /// Entity runtime id.
    pub entity_runtime_id: u64,
    /// 实体标识符字符串（**不是**数值类型 id）。
    ///
    /// Entity identifier string (**not** a numeric type id).
    pub identifier: String,
    /// 脚部坐标（与 `MoveEntityAbsolute` 同一基准，不加渲染偏移）。
    ///
    /// Feet coordinates (same basis as `MoveEntityAbsolute`, no render offset).
    pub x: f32,
    pub y: f32,
    pub z: f32,
    /// 初速度。
    ///
    /// Initial velocity.
    pub motion_x: f32,
    pub motion_y: f32,
    pub motion_z: f32,
    /// 俯仰角（度）。`Vector2f` 的第一分量即 pitch。
    ///
    /// Pitch in degrees; the first `Vector2f` component.
    pub pitch: f32,
    /// 偏航角（度）。`Vector2f` 的第二分量。
    ///
    /// Yaw in degrees; the second `Vector2f` component.
    pub yaw: f32,
    /// 头部偏航角（度）。
    ///
    /// Head yaw in degrees.
    pub head_yaw: f32,
    /// 身体偏航角（度）。
    ///
    /// Body yaw in degrees.
    pub body_yaw: f32,
    /// 实体元数据（`EntityKeys`/`EntityFlags` 键序由调用方构造）。
    ///
    /// Entity metadata (the caller builds the `EntityKeys`/`EntityFlags` entries).
    pub metadata: Vec<EntityMetadataEntry>,
}

impl Writer for AddEntity {
    /// 写入 AddEntity 包体（v557/2168 布局）。
    ///
    /// Writes the AddEntity body (v557/2168 layout).
    ///
    /// - `buf`: 输出字节写入器
    ///
    /// # Errors
    /// 写入缓冲区失败时返回 IO 错误。
    fn write(&self, buf: &mut ByteWriter) -> Result<(), Error> {
        buf.write_var_i64(self.entity_unique_id)?;
        buf.write_var_u64(self.entity_runtime_id)?;
        buf.write_string(&self.identifier)?;
        buf.write_f32_le(self.x)?;
        buf.write_f32_le(self.y)?;
        buf.write_f32_le(self.z)?;
        buf.write_f32_le(self.motion_x)?;
        buf.write_f32_le(self.motion_y)?;
        buf.write_f32_le(self.motion_z)?;
        // Vector2f rotation: (pitch, yaw) in that order.
        buf.write_f32_le(self.pitch)?;
        buf.write_f32_le(self.yaw)?;
        buf.write_f32_le(self.head_yaw)?;
        // v557 added body_yaw; skipping it shifts every later field.
        buf.write_f32_le(self.body_yaw)?;
        // Attributes: always empty in this version. NOTE the per-entry layout is
        // `name + min + current + max` (AddActorSerializer_v291::writeAttribute),
        // NOT the UpdateAttributes (0x1d) layout, so no shared writer here.
        buf.write_var_u32(0)?;
        write_entity_metadata(buf, &self.metadata)?;
        // Synced properties: int count + float count (both zero, like SetEntityData).
        buf.write_var_u32(0)?;
        buf.write_var_u32(0)?;
        // Actor links (riding): none in this version.
        buf.write_var_u32(0)
    }
}

impl Reader<AddEntity> for AddEntity {
    /// 不支持解码：服务端只发送实体生成。
    ///
    /// Decoding is unsupported: the server only sends entity spawns.
    ///
    /// # Errors
    /// 始终返回 [`std::io::ErrorKind::Unsupported`] 错误。
    fn read(_buf: &mut ByteReader) -> Result<Self, Error> {
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "AddEntity decode is unsupported",
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sc_binary::interfaces::{Reader, Writer};

    /// `AddEntity`(0x0d) 的金标字节：v557/2168 布局逐字段断言。
    ///
    /// Golden bytes for `AddEntity` (0x0d): every v557/2168 field asserted in order.
    ///
    /// 这个测试是包布局的兼容性契约：任何字段顺序、宽度或“漏写 body_yaw”的改动都
    /// 会让它失败（协议库中 v2168 沿用 v557 序列化器，所以布局不会随版本变化）。
    ///
    /// This test is the layout's compatibility contract: reordering fields,
    /// changing a width or dropping `body_yaw` fails it (v2168 inherits the v557
    /// serializer, so the layout is version-stable here).
    #[test]
    fn add_entity_matches_v557_wire_layout() {
        let packet = AddEntity {
            entity_unique_id: 7,
            entity_runtime_id: 300,
            identifier: "minecraft:zombie".to_string(),
            x: 1.5,
            y: 64.0,
            z: -2.25,
            motion_x: 0.0,
            motion_y: 0.0,
            motion_z: 0.0,
            pitch: 0.0,
            yaw: -90.0,
            head_yaw: -90.0,
            body_yaw: -90.0,
            metadata: Vec::new(),
        };
        let mut writer = ByteWriter::new();
        packet.write(&mut writer).unwrap();

        let mut expected: Vec<u8> = Vec::new();
        expected.extend_from_slice(&[0x0E]); // zigzag varint64 unique id 7
        expected.extend_from_slice(&[0xAC, 0x02]); // varuint64 runtime id 300
        expected.push(0x10); // varuint string length 16
        expected.extend_from_slice(b"minecraft:zombie");
        expected.extend_from_slice(&[0x00, 0x00, 0xC0, 0x3F]); // x 1.5
        expected.extend_from_slice(&[0x00, 0x00, 0x80, 0x42]); // y 64.0
        expected.extend_from_slice(&[0x00, 0x00, 0x10, 0xC0]); // z -2.25
        expected.extend_from_slice(&[0x00; 12]); // motion 0,0,0
        expected.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]); // pitch
        expected.extend_from_slice(&[0x00, 0x00, 0xB4, 0xC2]); // yaw -90
        expected.extend_from_slice(&[0x00, 0x00, 0xB4, 0xC2]); // head yaw
        expected.extend_from_slice(&[0x00, 0x00, 0xB4, 0xC2]); // body yaw (v557)
        expected.push(0x00); // attributes: none
        expected.push(0x00); // metadata: none
        expected.extend_from_slice(&[0x00, 0x00]); // synced properties: 0 int, 0 float
        expected.push(0x00); // actor links: none

        assert_eq!(writer.as_slice(), expected.as_slice());
    }

    /// 元数据条目沿用与 `SetEntityData`/`AddItemEntity` 相同的键/类型/legacy 三段头。
    ///
    /// Metadata entries use the same key/type/legacy-type header as
    /// `SetEntityData` / `AddItemEntity`.
    #[test]
    fn add_entity_writes_metadata_with_legacy_type_byte() {
        use crate::protocol::server::entity_metadata::EntityDataTypes;
        use crate::protocol::server::misc::EntityMetadataValue;
        let packet = AddEntity {
            entity_unique_id: 1,
            entity_runtime_id: 1,
            identifier: "minecraft:cow".to_string(),
            x: 0.0,
            y: 0.0,
            z: 0.0,
            motion_x: 0.0,
            motion_y: 0.0,
            motion_z: 0.0,
            pitch: 0.0,
            yaw: 0.0,
            head_yaw: 0.0,
            body_yaw: 0.0,
            metadata: vec![EntityMetadataEntry {
                key: 1,
                data_type: EntityDataTypes::INT,
                value: EntityMetadataValue::Int(20),
            }],
        };
        let mut writer = ByteWriter::new();
        packet.write(&mut writer).unwrap();
        let bytes = writer.as_slice();
        let header_len = 1 + 1 + (1 + "minecraft:cow".len()) + 10 * 4;
        let tail = &bytes[header_len..];
        // attributes 0, metadata count 1, key 1, type 2, legacy type 2, zigzag varint 20 = 0x28,
        // then properties 0/0 and links 0.
        assert_eq!(
            tail,
            &[0x00, 0x01, 0x01, 0x02, 0x02, 0x28, 0x00, 0x00, 0x00],
            "metadata header must match the shared entity-metadata writer"
        );
    }

    /// 服务端只发不收：解码路径显式不支持（与其它 server-only 包一致）。
    ///
    /// Server-only: decoding is explicitly unsupported, like other send-only packets.
    #[test]
    fn add_entity_decode_is_unsupported() {
        let mut reader = ByteReader::from(&[0u8; 4][..]);
        let error = <AddEntity as Reader<AddEntity>>::read(&mut reader)
            .expect_err("AddEntity must not decode");
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
    }


    #[test]
    fn writes_runtime_varint_then_u8_event_then_varint_data() {
        let packet = EntityEvent {
            entity_runtime_id: 300,
            event_type: actor_event::UPDATE_STACK_SIZE,
            data: 64,
            fire_at_position: None,
        };
        let mut writer = ByteWriter::new();
        packet.write(&mut writer).unwrap();
        // varuint64(300) = 0xAC 0x02, u8 50, zigzag varint32(64) = 0x80 0x01,
        // trailing fire_at_position option absent: 0x00.
        assert_eq!(writer.as_slice(), &[0xAC, 0x02, 50, 0x80, 0x01, 0x00]);
        let mut reader = ByteReader::from(writer.as_slice());
        assert_eq!(EntityEvent::read(&mut reader).unwrap(), packet);
        assert!(reader.as_slice().is_empty(), "exact field boundaries");
    }

    #[test]
    fn round_trips_the_optional_fire_position() {
        let packet = EntityEvent {
            entity_runtime_id: 7,
            event_type: actor_event::FEED,
            data: 12,
            fire_at_position: Some([1.5, 64.0, -3.25]),
        };
        let mut writer = ByteWriter::new();
        packet.write(&mut writer).unwrap();
        let mut reader = ByteReader::from(writer.as_slice());
        assert_eq!(EntityEvent::read(&mut reader).unwrap(), packet);
        assert!(reader.as_slice().is_empty());
    }

    /// 真实抓包：客户端吃完一个苹果后上报的 FEED（此前被当作不可解码丢弃）。
    ///
    /// Captured bytes: the FEED a client reports after swallowing an apple, which
    /// this repo used to drop as undecodable.
    #[test]
    fn decodes_a_captured_client_feed() {
        let captured = [0x01u8, 0x39, 0x80, 0x80, 0xE8, 0x11, 0x00];
        let mut reader = ByteReader::from(&captured[..]);
        let packet = EntityEvent::read(&mut reader).unwrap();
        assert_eq!(
            packet,
            EntityEvent {
                entity_runtime_id: 1,
                event_type: actor_event::FEED,
                data: 285 << 16,
                fire_at_position: None,
            }
        );
        assert_eq!(feed_item_id(packet.data), 285, "285 is apple on the wire");
        assert!(reader.as_slice().is_empty(), "every byte accounted for");
    }
}
