//! `.mcstructure`（Bedrock LE NBT）与 Java `.nbt`（GZip BE NBT）只读结构模板解析与旋转镜像变换。

use std::io::Read;

use flate2::read::GzDecoder;
use sc_binary::ByteReader;
use sc_nbt::local::{BedrockLocalNbt, JavaLocalNbt};
use sc_nbt::reader::NbtReader;
use sc_nbt::{CompoundNbt, NbtValue};
use sc_world::block_dictionary::resolve_or_register_default;
use sc_world::chunk::BlockRuntimeId;

/// 水平顺时针 90° 步进旋转。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructureRotation {
    None,
    Cw90,
    Cw180,
    Cw270,
}

impl StructureRotation {
    #[inline]
    pub const fn transform(self, x: i32, z: i32) -> (i32, i32) {
        match self {
            Self::None => (x, z),
            Self::Cw90 => (-z, x),
            Self::Cw180 => (-x, -z),
            Self::Cw270 => (z, -x),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StructureMirror {
    None,
    LeftRight,
    FrontBack,
}

#[derive(Clone, Debug)]
pub struct TemplateBlock {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub block: BlockRuntimeId,
    pub is_air_like: bool,
}

#[derive(Clone, Debug)]
pub struct TemplateJigsaw {
    pub x: i32,
    pub y: i32,
    pub z: i32,
    pub name: String,
    pub target: String,
    pub pool: String,
    pub final_state: String,
}

#[derive(Clone, Debug)]
pub struct StructureTemplate {
    pub size: [i32; 3],
    pub blocks: Vec<TemplateBlock>,
    pub jigsaws: Vec<TemplateJigsaw>,
}

impl StructureTemplate {
    /// 自动探测格式并加载 `.mcstructure`（Bedrock LE NBT）或 `.nbt`（Java GZip BE NBT）。
    pub fn parse_bytes(bytes: &[u8]) -> Option<Self> {
        // GZip magic: 0x1f 0x8b
        if bytes.len() >= 2 && bytes[0] == 0x1f && bytes[1] == 0x8b {
            let mut dec = GzDecoder::new(bytes);
            let mut raw = Vec::new();
            if dec.read_to_end(&mut raw).is_ok() {
                if let Some(t) = Self::parse_java_nbt(&raw) {
                    return Some(t);
                }
            }
        }
        Self::parse_mcstructure(bytes).or_else(|| Self::parse_java_nbt(bytes))
    }

    pub fn parse_mcstructure(bytes: &[u8]) -> Option<Self> {
        let mut reader = ByteReader::from(bytes);
        let root = NbtReader::from_reader(&mut reader)
            .read::<BedrockLocalNbt>()
            .ok()?;
        let NbtValue::Compound(comp) = root else {
            return None;
        };
        let size = extract_i32_list(&comp, "size")?;
        let [sx, sy, sz] = size;
        if sx <= 0 || sy <= 0 || sz <= 0 || sx > 256 || sy > 256 || sz > 256 {
            return None;
        }
        let structure = match comp.get("structure") {
            Some(NbtValue::Compound(c)) => c,
            _ => return None,
        };
        let indices_list = match structure.get("block_indices") {
            Some(NbtValue::List(l)) => l,
            _ => return None,
        };
        let layer0 = match indices_list.first() {
            Some(NbtValue::List(l)) => l,
            _ => return None,
        };
        let palette_comp = match structure.get("palette") {
            Some(NbtValue::Compound(c)) => c,
            _ => return None,
        };
        let default_pal = match palette_comp.get("default") {
            Some(NbtValue::Compound(c)) => c,
            _ => return None,
        };
        let block_palette = match default_pal.get("block_palette") {
            Some(NbtValue::List(l)) => l,
            _ => return None,
        };

        let mut palette_ids = Vec::with_capacity(block_palette.len());
        let mut palette_void = Vec::with_capacity(block_palette.len());
        for entry in block_palette {
            let name = match entry {
                NbtValue::Compound(c) => match c.get("name") {
                    Some(NbtValue::String(s)) => s.as_str(),
                    _ => "minecraft:air",
                },
                _ => "minecraft:air",
            };
            let is_void = name == "minecraft:structure_void" || name == "minecraft:structure_block";
            palette_void.push(is_void);
            palette_ids.push(BlockRuntimeId(resolve_or_register_default(name)));
        }

        let mut blocks = Vec::new();
        for (linear, idx_v) in layer0.iter().enumerate() {
            let pal_idx = match idx_v {
                NbtValue::Int(i) if *i >= 0 => *i as usize,
                _ => continue,
            };
            if pal_idx >= palette_ids.len() || palette_void[pal_idx] {
                continue;
            }
            let z = (linear as i32) % sz;
            let y = ((linear as i32) / sz) % sy;
            let x = (linear as i32) / (sz * sy);
            blocks.push(TemplateBlock {
                x,
                y,
                z,
                block: palette_ids[pal_idx],
                is_air_like: false,
            });
        }

        Some(Self {
            size,
            blocks,
            jigsaws: Vec::new(),
        })
    }

    pub fn parse_java_nbt(bytes: &[u8]) -> Option<Self> {
        let mut reader = ByteReader::from(bytes);
        let root = NbtReader::from_reader(&mut reader)
            .read::<JavaLocalNbt>()
            .ok()?;
        let NbtValue::Compound(comp) = root else {
            return None;
        };
        let size = extract_i32_list(&comp, "size")?;
        let palette_list = match comp.get("palette") {
            Some(NbtValue::List(l)) => l,
            _ => return None,
        };
        let mut palette_ids = Vec::with_capacity(palette_list.len());
        let mut palette_names = Vec::with_capacity(palette_list.len());
        for entry in palette_list {
            let name = match entry {
                NbtValue::Compound(c) => match c.get("Name") {
                    Some(NbtValue::String(s)) => s.as_str(),
                    _ => "minecraft:air",
                },
                _ => "minecraft:air",
            };
            palette_names.push(name.to_string());
            palette_ids.push(BlockRuntimeId(resolve_or_register_default(name)));
        }

        let block_list = match comp.get("blocks") {
            Some(NbtValue::List(l)) => l,
            _ => return None,
        };
        let mut blocks = Vec::with_capacity(block_list.len());
        let mut jigsaws = Vec::new();
        for item in block_list {
            let NbtValue::Compound(b) = item else {
                continue;
            };
            let pos = extract_i32_list(b, "pos")?;
            let state = match b.get("state") {
                Some(NbtValue::Int(i)) if *i >= 0 => *i as usize,
                _ => continue,
            };
            if state >= palette_ids.len() {
                continue;
            }
            let name = &palette_names[state];
            if name == "minecraft:structure_void" {
                continue;
            }
            if name == "minecraft:jigsaw" {
                if let Some(NbtValue::Compound(nbt)) = b.get("nbt") {
                    jigsaws.push(TemplateJigsaw {
                        x: pos[0],
                        y: pos[1],
                        z: pos[2],
                        name: get_str(nbt, "name"),
                        target: get_str(nbt, "target"),
                        pool: get_str(nbt, "pool"),
                        final_state: get_str(nbt, "final_state"),
                    });
                }
                continue;
            }
            blocks.push(TemplateBlock {
                x: pos[0],
                y: pos[1],
                z: pos[2],
                block: palette_ids[state],
                is_air_like: name == "minecraft:air",
            });
        }
        Some(Self {
            size,
            blocks,
            jigsaws,
        })
    }
}

fn extract_i32_list(comp: &CompoundNbt, key: &str) -> Option<[i32; 3]> {
    let Some(NbtValue::List(l)) = comp.get(key) else {
        return None;
    };
    if l.len() != 3 {
        return None;
    }
    let a = match l[0] {
        NbtValue::Int(i) => i,
        _ => return None,
    };
    let b = match l[1] {
        NbtValue::Int(i) => i,
        _ => return None,
    };
    let c = match l[2] {
        NbtValue::Int(i) => i,
        _ => return None,
    };
    Some([a, b, c])
}

fn get_str(comp: &CompoundNbt, key: &str) -> String {
    match comp.get(key) {
        Some(NbtValue::String(s)) => s.clone(),
        _ => String::new(),
    }
}
