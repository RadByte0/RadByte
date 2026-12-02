//! Pure-Rust vanilla `server-26.3.jar` datapack loader (`data/minecraft/worldgen/` & `structure/*.nbt`).

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use flate2::read::{DeflateDecoder, GzDecoder};
use rad_core::protocol::nbt::{NbtTag, decode_named_nbt};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct BlockStateRef {
    #[serde(rename = "Name")]
    pub name: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NoiseRangeDef {
    pub min_y: i32,
    pub height: i32,
}

#[derive(Debug, Clone, Deserialize)]
pub struct NoiseSettingsDef {
    pub sea_level: i32,
    pub noise: NoiseRangeDef,
    #[serde(default = "default_true")]
    pub aquifers_enabled: bool,
    #[serde(default = "default_true")]
    pub ore_veins_enabled: bool,
    pub default_block: BlockStateRef,
    pub default_fluid: BlockStateRef,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct BiomeDef {
    pub temperature: f32,
    pub downfall: f32,
    #[serde(default = "default_true")]
    pub has_precipitation: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlacedFeatureDef {
    pub feature: serde_json::Value,
    #[serde(default)]
    pub placement: Vec<serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructureTemplate {
    pub size: [i32; 3],
    pub palette: Vec<String>,
    pub blocks: Vec<([i32; 3], usize)>,
}

impl StructureTemplate {
    /// Parses a gzipped vanilla `structure/*.nbt` template.
    #[must_use]
    pub fn from_gzipped_nbt(bytes: &[u8]) -> Option<Self> {
        let mut decoder = GzDecoder::new(bytes);
        let mut raw = Vec::new();
        decoder.read_to_end(&mut raw).ok()?;
        let mut slice = raw.as_slice();
        let (_name, root) = decode_named_nbt(&mut slice).ok()?;
        let NbtTag::Compound(map) = root else {
            return None;
        };
        let mut size = [0_i32; 3];
        if let Some(NbtTag::List(sz)) = map.get("size")
            && sz.len() == 3
        {
            for (i, item) in sz.iter().enumerate() {
                if let NbtTag::Int(v) = item {
                    size[i] = *v;
                }
            }
        }
        let mut palette = Vec::new();
        if let Some(NbtTag::List(pal)) = map.get("palette") {
            for entry in pal {
                if let NbtTag::Compound(p) = entry
                    && let Some(NbtTag::String(name)) = p.get("Name")
                {
                    palette.push(name.clone());
                }
            }
        }
        let mut blocks = Vec::new();
        if let Some(NbtTag::List(blks)) = map.get("blocks") {
            for entry in blks {
                if let NbtTag::Compound(b) = entry
                    && let (Some(NbtTag::List(pos)), Some(NbtTag::Int(state))) =
                        (b.get("pos"), b.get("state"))
                    && pos.len() == 3
                    && *state >= 0
                {
                    let (NbtTag::Int(x), NbtTag::Int(y), NbtTag::Int(z)) =
                        (&pos[0], &pos[1], &pos[2])
                    else {
                        continue;
                    };
                    blocks.push(([*x, *y, *z], *state as usize));
                }
            }
        }
        Some(Self {
            size,
            palette,
            blocks,
        })
    }
}

/// Reads entries matching `prefix` from a ZIP/JAR file using pure Rust (stored + Deflate).
pub fn read_jar_entries(
    jar_path: &Path,
    prefix: &str,
) -> std::io::Result<BTreeMap<String, Vec<u8>>> {
    let data = std::fs::read(jar_path)?;
    let mut out = BTreeMap::new();
    let mut off = 0_usize;
    while off + 30 <= data.len() {
        if data[off..off + 4] != [0x50, 0x4B, 0x03, 0x04] {
            break;
        }
        let method = u16::from_le_bytes([data[off + 8], data[off + 9]]);
        let comp_size = u32::from_le_bytes([
            data[off + 18],
            data[off + 19],
            data[off + 20],
            data[off + 21],
        ]) as usize;
        let name_len = u16::from_le_bytes([data[off + 26], data[off + 27]]) as usize;
        let extra_len = u16::from_le_bytes([data[off + 28], data[off + 29]]) as usize;
        let name_start = off + 30;
        let data_start = name_start
            .saturating_add(name_len)
            .saturating_add(extra_len);
        let data_end = data_start.saturating_add(comp_size);
        if data_end > data.len() {
            break;
        }
        if let Ok(name) = std::str::from_utf8(&data[name_start..name_start + name_len])
            && name.starts_with(prefix)
        {
            let payload = &data[data_start..data_end];
            if method == 0 {
                out.insert(name.to_owned(), payload.to_vec());
            } else if method == 8 {
                let mut dec = DeflateDecoder::new(payload);
                let mut decompressed = Vec::new();
                if dec.read_to_end(&mut decompressed).is_ok() {
                    out.insert(name.to_owned(), decompressed);
                }
            }
        }
        off = data_end;
    }
    Ok(out)
}

#[derive(Debug, Clone)]
pub struct VanillaDatapack {
    pub noise_settings: BTreeMap<String, NoiseSettingsDef>,
    pub biomes: BTreeMap<String, BiomeDef>,
    pub placed_features: BTreeMap<String, PlacedFeatureDef>,
    pub structures: BTreeMap<String, StructureTemplate>,
}

impl VanillaDatapack {
    /// Loads `data/minecraft/worldgen/` and `data/minecraft/structure/` from `jar_path` with fallback defaults.
    #[must_use]
    pub fn load_from_jar_or_fallback(jar_path: Option<&Path>) -> Self {
        let mut pack = Self::fallback();
        let Some(path) = jar_path.filter(|p| p.is_file()) else {
            return pack;
        };
        let Ok(entries) = read_jar_entries(path, "data/minecraft/") else {
            return pack;
        };
        for (name, bytes) in entries {
            if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/noise_settings/")
                .and_then(|s| s.strip_suffix(".json"))
                && let Ok(def) = serde_json::from_slice::<NoiseSettingsDef>(&bytes)
            {
                pack.noise_settings.insert(key.to_owned(), def);
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/biome/")
                .and_then(|s| s.strip_suffix(".json"))
                && let Ok(def) = serde_json::from_slice::<BiomeDef>(&bytes)
            {
                pack.biomes.insert(key.to_owned(), def);
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/placed_feature/")
                .and_then(|s| s.strip_suffix(".json"))
                && let Ok(def) = serde_json::from_slice::<PlacedFeatureDef>(&bytes)
            {
                pack.placed_features.insert(key.to_owned(), def);
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/structure/")
                .and_then(|s| s.strip_suffix(".nbt"))
                && let Some(tmpl) = StructureTemplate::from_gzipped_nbt(&bytes)
            {
                pack.structures.insert(key.to_owned(), tmpl);
            }
        }
        pack
    }

    #[must_use]
    pub fn fallback() -> Self {
        let mut noise_settings = BTreeMap::new();
        noise_settings.insert(
            "overworld".to_owned(),
            NoiseSettingsDef {
                sea_level: 63,
                noise: NoiseRangeDef {
                    min_y: -64,
                    height: 384,
                },
                aquifers_enabled: true,
                ore_veins_enabled: true,
                default_block: BlockStateRef {
                    name: "minecraft:stone".to_owned(),
                },
                default_fluid: BlockStateRef {
                    name: "minecraft:water".to_owned(),
                },
            },
        );
        noise_settings.insert(
            "nether".to_owned(),
            NoiseSettingsDef {
                sea_level: 32,
                noise: NoiseRangeDef {
                    min_y: 0,
                    height: 128,
                },
                aquifers_enabled: false,
                ore_veins_enabled: false,
                default_block: BlockStateRef {
                    name: "minecraft:netherrack".to_owned(),
                },
                default_fluid: BlockStateRef {
                    name: "minecraft:lava".to_owned(),
                },
            },
        );
        noise_settings.insert(
            "end".to_owned(),
            NoiseSettingsDef {
                sea_level: 0,
                noise: NoiseRangeDef {
                    min_y: 0,
                    height: 128,
                },
                aquifers_enabled: false,
                ore_veins_enabled: false,
                default_block: BlockStateRef {
                    name: "minecraft:end_stone".to_owned(),
                },
                default_fluid: BlockStateRef {
                    name: "minecraft:air".to_owned(),
                },
            },
        );
        Self {
            noise_settings,
            biomes: BTreeMap::new(),
            placed_features: BTreeMap::new(),
            structures: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use rad_core::protocol::nbt::encode_named_nbt;
    use std::io::Write;

    fn write_stored_zip_entry(buf: &mut Vec<u8>, name: &str, payload: &[u8]) {
        buf.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
        buf.extend_from_slice(&20_u16.to_le_bytes());
        buf.extend_from_slice(&0_u16.to_le_bytes());
        buf.extend_from_slice(&0_u16.to_le_bytes());
        buf.extend_from_slice(&0_u16.to_le_bytes());
        buf.extend_from_slice(&0_u16.to_le_bytes());
        buf.extend_from_slice(&0_u32.to_le_bytes());
        buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
        buf.extend_from_slice(&0_u16.to_le_bytes());
        buf.extend_from_slice(name.as_bytes());
        buf.extend_from_slice(payload);
    }

    #[test]
    fn datapack_falls_back_cleanly_when_jar_is_missing() {
        let pack = VanillaDatapack::load_from_jar_or_fallback(Some(Path::new(
            "nonexistent-server-26.3.jar",
        )));
        assert_eq!(pack.noise_settings["overworld"].sea_level, 63);
        assert_eq!(pack.noise_settings["nether"].sea_level, 32);
        assert_eq!(pack.noise_settings["end"].noise.height, 128);
    }

    #[test]
    fn datapack_parses_jar_zip_worldgen_json_and_nbt_templates() {
        let dir = std::env::temp_dir().join(format!("rad-datapack-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("server-26.3.jar");

        let mut zip = Vec::new();
        let biome_json = br#"{"temperature": 0.8, "downfall": 0.4, "has_precipitation": true}"#;
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/biome/plains.json",
            biome_json,
        );

        let nbt_root = NbtTag::Compound(BTreeMap::from([
            (
                "size".to_owned(),
                NbtTag::List(vec![NbtTag::Int(1), NbtTag::Int(1), NbtTag::Int(1)]),
            ),
            (
                "palette".to_owned(),
                NbtTag::List(vec![NbtTag::Compound(BTreeMap::from([(
                    "Name".to_owned(),
                    NbtTag::String("minecraft:stone".to_owned()),
                )]))]),
            ),
            (
                "blocks".to_owned(),
                NbtTag::List(vec![NbtTag::Compound(BTreeMap::from([
                    (
                        "pos".to_owned(),
                        NbtTag::List(vec![NbtTag::Int(0), NbtTag::Int(0), NbtTag::Int(0)]),
                    ),
                    ("state".to_owned(), NbtTag::Int(0)),
                ]))]),
            ),
        ]));
        let mut raw_nbt = Vec::new();
        encode_named_nbt("", &nbt_root, &mut raw_nbt).unwrap();
        let mut gz = GzEncoder::new(Vec::new(), Compression::default());
        gz.write_all(&raw_nbt).unwrap();
        let gz_bytes = gz.finish().unwrap();
        write_stored_zip_entry(&mut zip, "data/minecraft/structure/test_box.nbt", &gz_bytes);

        std::fs::write(&jar, &zip).unwrap();

        let pack = VanillaDatapack::load_from_jar_or_fallback(Some(&jar));
        assert!(pack.biomes.contains_key("plains"));
        let tmpl = pack.structures.get("test_box").expect("test_box.nbt");
        assert_eq!(tmpl.size, [1, 1, 1]);
        assert_eq!(tmpl.palette, vec!["minecraft:stone"]);
        assert_eq!(tmpl.blocks, vec![([0, 0, 0], 0)]);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
