//! Pure-Rust vanilla `server-26.3.jar` datapack loader (`data/minecraft/worldgen/` & `structure/*.nbt`).

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use flate2::read::{DeflateDecoder, GzDecoder};
use rad_core::protocol::nbt::{NbtTag, decode_named_nbt};
use serde::Deserialize;

#[derive(Debug, Clone)]
pub struct BlockStateRef {
    pub name: String,
}

impl<'de> Deserialize<'de> for BlockStateRef {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let value = serde_json::Value::deserialize(deserializer)?;
        let name = match value {
            serde_json::Value::String(name) => name,
            serde_json::Value::Object(map) => map
                .get("Name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            _ => {
                return Err(serde::de::Error::custom(
                    "expected a block state string or {Name: ...} object",
                ));
            }
        };
        Ok(Self { name })
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct NoiseRangeDef {
    pub min_y: i32,
    pub height: i32,
    #[serde(default = "default_one")]
    pub size_horizontal: i32,
    #[serde(default = "default_one")]
    pub size_vertical: i32,
}

fn default_one() -> i32 {
    1
}

/// A `worldgen/noise/*.json` noise parameter definition.
///
/// Supports both the legacy `firstOctave`/`amplitudes` shape and the 26.3
/// `base_octave`/`octave_count`/`base_amplitude`/`amplitude_modifiers` shape.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct NoiseDef {
    #[serde(rename = "firstOctave", default)]
    pub first_octave: Option<i32>,
    #[serde(default)]
    pub amplitudes: Option<Vec<f64>>,
    #[serde(default)]
    pub base_octave: Option<i32>,
    #[serde(default)]
    pub octave_count: Option<usize>,
    #[serde(default)]
    pub base_amplitude: Option<f64>,
    #[serde(default)]
    pub amplitude_modifiers: Option<Vec<f64>>,
}

impl NoiseDef {
    /// First octave of this noise.
    #[must_use]
    pub fn first_octave(&self) -> i32 {
        self.first_octave.or(self.base_octave).unwrap_or(0)
    }

    /// Per-octave amplitudes, normalized from either JSON shape.
    #[must_use]
    pub fn amplitudes(&self) -> Vec<f64> {
        if let Some(amplitudes) = &self.amplitudes {
            return amplitudes.clone();
        }
        let base = self.base_amplitude.unwrap_or(1.0);
        let modifiers = self.amplitude_modifiers.as_deref();
        // Without an explicit count vanilla treats the noise as a single octave;
        // absent modifiers leave the base amplitude unchanged.
        let count = self
            .octave_count
            .unwrap_or_else(|| modifiers.map_or(1, <[f64]>::len));
        (0..count)
            .map(|index| {
                base * modifiers
                    .and_then(|modifiers| modifiers.get(index))
                    .copied()
                    .unwrap_or(1.0)
            })
            .collect()
    }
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
    /// Named density functions of the noise router (`final_density`, `continents`, ...).
    #[serde(default)]
    pub noise_router: BTreeMap<String, serde_json::Value>,
    /// Reference to the `worldgen/material_rule` used for surface generation.
    #[serde(default)]
    pub material_rule: Option<String>,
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
    /// Per-generation-step placed-feature lists (`features`).
    ///
    /// Indexed by the vanilla decoration step (`underground_ores` is step 6);
    /// each entry is a `minecraft:<path>` placed-feature reference.
    #[serde(default)]
    pub features: Vec<Vec<String>>,
    /// Configured carvers applied to this biome (`carvers`).
    ///
    /// The vanilla JSON writes either a single `minecraft:<path>` string or an
    /// array of them; both forms deserialize to this list.
    #[serde(default, deserialize_with = "deserialize_string_or_string_list")]
    pub carvers: Vec<String>,
}

/// Deserializes a field written either as one string or as an array of strings.
fn deserialize_string_or_string_list<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StringOrList {
        One(String),
        Many(Vec<String>),
    }

    Ok(match StringOrList::deserialize(deserializer)? {
        StringOrList::One(value) => vec![value],
        StringOrList::Many(values) => values,
    })
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlacedFeatureDef {
    pub feature: serde_json::Value,
    #[serde(default)]
    pub placement: Vec<serde_json::Value>,
}

/// One `tags/block/**/*.json` file.
#[derive(Debug, Clone, Default, Deserialize)]
struct BlockTagDef {
    #[serde(default)]
    values: Vec<serde_json::Value>,
}

impl BlockTagDef {
    /// Member identifiers, keeping `#` tag references for recursive resolution.
    ///
    /// Plain strings and `{id, required}` objects are accepted; an entry whose
    /// `required` is `false` simply resolves to nothing when the id is absent.
    fn member_ids(&self) -> Vec<String> {
        self.values
            .iter()
            .filter_map(|value| match value {
                serde_json::Value::String(id) => Some(id.clone()),
                serde_json::Value::Object(map) => map.get("id")?.as_str().map(str::to_owned),
                _ => None,
            })
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructureTemplate {
    /// Template size `[x, y, z]` in blocks.
    pub size: [i32; 3],
    /// Palette block names, indexed by the `state` values of [`Self::blocks`].
    pub palette: Vec<String>,
    /// NBT block-state properties of each palette entry, aligned with [`Self::palette`].
    ///
    /// 26.3 templates spell these `id`/`properties`; older templates use
    /// `Name`/`Properties`. Entries without a properties compound get an empty map.
    pub palette_properties: Vec<BTreeMap<String, String>>,
    /// Blocks as `([x, y, z], palette index)` relative to the template origin.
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
        let mut palette_properties = Vec::new();
        if let Some(NbtTag::List(pal)) = map.get("palette") {
            for entry in pal {
                // 26.3 structure NBT uses `id`/`properties`; accept the legacy
                // `Name`/`Properties` spelling as well.
                if let NbtTag::Compound(p) = entry
                    && let Some(NbtTag::String(name)) = p.get("id").or_else(|| p.get("Name"))
                {
                    palette.push(name.clone());
                    let mut properties = BTreeMap::new();
                    if let Some(NbtTag::Compound(props)) =
                        p.get("properties").or_else(|| p.get("Properties"))
                    {
                        for (key, value) in props {
                            if let NbtTag::String(value) = value {
                                properties.insert(key.clone(), value.clone());
                            }
                        }
                    }
                    palette_properties.push(properties);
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
            palette_properties,
            blocks,
        })
    }
}

fn decode_zip_payload(
    out: &mut BTreeMap<String, Vec<u8>>,
    name: &str,
    method: u16,
    payload: &[u8],
) {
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

fn read_zip_local_headers(data: &[u8], prefix: &str) -> BTreeMap<String, Vec<u8>> {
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
            decode_zip_payload(&mut out, name, method, &data[data_start..data_end]);
        }
        off = data_end;
    }
    out
}

/// Reads entries matching `prefix` from a ZIP/JAR byte slice using the ZIP Central Directory
/// (supporting entries with data descriptors where local-header sizes are zero), falling back
/// to local-header scanning for minimal synthetic ZIPs without an EOCD record.
fn read_zip_bytes(data: &[u8], prefix: &str) -> BTreeMap<String, Vec<u8>> {
    if data.len() < 22 {
        return read_zip_local_headers(data, prefix);
    }
    let min_eocd = data.len().saturating_sub(65_557);
    let Some(eocd_off) = (min_eocd..=data.len() - 22)
        .rev()
        .find(|&i| data[i..i + 4] == [0x50, 0x4B, 0x05, 0x06])
    else {
        return read_zip_local_headers(data, prefix);
    };
    let mut out = BTreeMap::new();
    let cd_size = u32::from_le_bytes([
        data[eocd_off + 12],
        data[eocd_off + 13],
        data[eocd_off + 14],
        data[eocd_off + 15],
    ]) as usize;
    let cd_offset = u32::from_le_bytes([
        data[eocd_off + 16],
        data[eocd_off + 17],
        data[eocd_off + 18],
        data[eocd_off + 19],
    ]) as usize;
    let cd_end = cd_offset.saturating_add(cd_size).min(data.len());
    let mut off = cd_offset;
    while off + 46 <= cd_end {
        if data[off..off + 4] != [0x50, 0x4B, 0x01, 0x02] {
            break;
        }
        let method = u16::from_le_bytes([data[off + 10], data[off + 11]]);
        let comp_size = u32::from_le_bytes([
            data[off + 20],
            data[off + 21],
            data[off + 22],
            data[off + 23],
        ]) as usize;
        let name_len = u16::from_le_bytes([data[off + 28], data[off + 29]]) as usize;
        let extra_len = u16::from_le_bytes([data[off + 30], data[off + 31]]) as usize;
        let comment_len = u16::from_le_bytes([data[off + 32], data[off + 33]]) as usize;
        let local_offset = u32::from_le_bytes([
            data[off + 42],
            data[off + 43],
            data[off + 44],
            data[off + 45],
        ]) as usize;
        let name_end = off.saturating_add(46).saturating_add(name_len);
        let next_off = name_end
            .saturating_add(extra_len)
            .saturating_add(comment_len);
        if next_off > cd_end {
            break;
        }
        if let Ok(name) = std::str::from_utf8(&data[off + 46..name_end])
            && name.starts_with(prefix)
            && local_offset + 30 <= data.len()
            && data[local_offset..local_offset + 4] == [0x50, 0x4B, 0x03, 0x04]
        {
            let local_name_len =
                u16::from_le_bytes([data[local_offset + 26], data[local_offset + 27]]) as usize;
            let local_extra_len =
                u16::from_le_bytes([data[local_offset + 28], data[local_offset + 29]]) as usize;
            let data_start = local_offset
                .saturating_add(30)
                .saturating_add(local_name_len)
                .saturating_add(local_extra_len);
            let data_end = data_start.saturating_add(comp_size);
            if data_end <= data.len() {
                decode_zip_payload(&mut out, name, method, &data[data_start..data_end]);
            }
        }
        off = next_off;
    }
    out
}

/// Reads entries matching `prefix` from a ZIP/JAR file using pure Rust (stored + Deflate).
pub fn read_jar_entries(
    jar_path: &Path,
    prefix: &str,
) -> std::io::Result<BTreeMap<String, Vec<u8>>> {
    let data = std::fs::read(jar_path)?;
    Ok(read_zip_bytes(&data, prefix))
}

fn read_pack_entries(path: &Path) -> Option<BTreeMap<String, Vec<u8>>> {
    if path.is_dir() {
        let mut out = BTreeMap::new();
        let mut stack = vec![path.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).ok()? {
                let entry = entry.ok()?;
                let entry_path = entry.path();
                if entry_path.is_dir() {
                    stack.push(entry_path);
                    continue;
                }
                let name = entry_path
                    .strip_prefix(path)
                    .ok()?
                    .to_string_lossy()
                    .replace('\\', "/");
                out.insert(name, std::fs::read(&entry_path).ok()?);
            }
        }
        Some(out)
    } else if path.is_file() {
        let data = std::fs::read(path).ok()?;
        let direct = read_zip_bytes(&data, "data/minecraft/");
        if !direct.is_empty() {
            return Some(direct);
        }
        // Mojang bundler JARs store the actual server JAR under META-INF/versions/.
        let nested = read_zip_bytes(&data, "META-INF/versions/");
        let (_, inner_bytes) = nested
            .into_iter()
            .find(|(name, _)| name.ends_with(".jar"))?;
        Some(read_zip_bytes(&inner_bytes, "data/minecraft/"))
    } else {
        None
    }
}

#[derive(Debug, Clone)]
pub struct VanillaDatapack {
    pub noise_settings: BTreeMap<String, NoiseSettingsDef>,
    pub biomes: BTreeMap<String, BiomeDef>,
    pub placed_features: BTreeMap<String, PlacedFeatureDef>,
    pub structures: BTreeMap<String, StructureTemplate>,
    /// `worldgen/noise/*.json` keyed by `minecraft:<path>`.
    pub noises: BTreeMap<String, NoiseDef>,
    /// `worldgen/density_function/**/*.json` keyed by `minecraft:<path>`.
    pub density_functions: BTreeMap<String, serde_json::Value>,
    /// `worldgen/material_rule/**/*.json` keyed by `minecraft:<path>`.
    pub material_rules: BTreeMap<String, serde_json::Value>,
    /// `worldgen/material_condition/**/*.json` keyed by `minecraft:<path>`.
    pub material_conditions: BTreeMap<String, serde_json::Value>,
    /// `worldgen/feature/**/*.json` keyed by `minecraft:<path>`.
    pub features: BTreeMap<String, serde_json::Value>,
    /// `worldgen/carver/**/*.json` keyed by `minecraft:<path>`.
    ///
    /// Kept as raw JSON; [`crate::world::vanilla::carver::parse_configured_carver`]
    /// turns each entry into a typed carver configuration.
    pub configured_carvers: BTreeMap<String, serde_json::Value>,
    /// `tags/block/**/*.json` keyed by `minecraft:<path>`.
    ///
    /// Values are block names or `#tag` references; nested references are
    /// resolved (with cycle protection) by the feature pipeline.
    pub block_tags: BTreeMap<String, Vec<String>>,
}

impl VanillaDatapack {
    /// Loads `data/minecraft/worldgen/` and `data/minecraft/structure/` from a jar or an
    /// extracted datapack directory with fallback defaults.
    #[must_use]
    pub fn load_from_jar_or_fallback(jar_path: Option<&Path>) -> Self {
        let mut pack = Self::fallback();
        let Some(path) = jar_path.filter(|p| p.is_file() || p.is_dir()) else {
            return pack;
        };
        let Some(entries) = read_pack_entries(path) else {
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
                .strip_prefix("data/minecraft/worldgen/feature/")
                .and_then(|s| s.strip_suffix(".json"))
                && let Ok(def) = serde_json::from_slice::<serde_json::Value>(&bytes)
            {
                pack.features.insert(format!("minecraft:{key}"), def);
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/structure/")
                .and_then(|s| s.strip_suffix(".nbt"))
                && let Some(tmpl) = StructureTemplate::from_gzipped_nbt(&bytes)
                // Templates without any placeable block would match their
                // structure kind and silently suppress the legacy placeholder
                // in `structures::place_structures_in_chunk_with_templates`,
                // so they are not registered at all.
                && !tmpl.palette.is_empty()
                && !tmpl.blocks.is_empty()
            {
                pack.structures.insert(key.to_owned(), tmpl);
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/noise/")
                .and_then(|s| s.strip_suffix(".json"))
                && let Ok(def) = serde_json::from_slice::<NoiseDef>(&bytes)
            {
                pack.noises.insert(format!("minecraft:{key}"), def);
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/density_function/")
                .and_then(|s| s.strip_suffix(".json"))
                && let Ok(def) = serde_json::from_slice::<serde_json::Value>(&bytes)
            {
                pack.density_functions
                    .insert(format!("minecraft:{key}"), def);
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/material_rule/")
                .and_then(|s| s.strip_suffix(".json"))
                && let Ok(def) = serde_json::from_slice::<serde_json::Value>(&bytes)
            {
                pack.material_rules.insert(format!("minecraft:{key}"), def);
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/material_condition/")
                .and_then(|s| s.strip_suffix(".json"))
                && let Ok(def) = serde_json::from_slice::<serde_json::Value>(&bytes)
            {
                pack.material_conditions
                    .insert(format!("minecraft:{key}"), def);
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/carver/")
                .and_then(|s| s.strip_suffix(".json"))
                && let Ok(def) = serde_json::from_slice::<serde_json::Value>(&bytes)
            {
                pack.configured_carvers
                    .insert(format!("minecraft:{key}"), def);
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/tags/block/")
                .and_then(|s| s.strip_suffix(".json"))
                && let Ok(def) = serde_json::from_slice::<BlockTagDef>(&bytes)
            {
                pack.block_tags
                    .insert(format!("minecraft:{key}"), def.member_ids());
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
                    size_horizontal: 1,
                    size_vertical: 1,
                },
                aquifers_enabled: true,
                ore_veins_enabled: true,
                default_block: BlockStateRef {
                    name: "minecraft:stone".to_owned(),
                },
                default_fluid: BlockStateRef {
                    name: "minecraft:water".to_owned(),
                },
                noise_router: BTreeMap::new(),
                material_rule: None,
            },
        );
        noise_settings.insert(
            "nether".to_owned(),
            NoiseSettingsDef {
                sea_level: 32,
                noise: NoiseRangeDef {
                    min_y: 0,
                    height: 128,
                    size_horizontal: 1,
                    size_vertical: 1,
                },
                aquifers_enabled: false,
                ore_veins_enabled: false,
                default_block: BlockStateRef {
                    name: "minecraft:netherrack".to_owned(),
                },
                default_fluid: BlockStateRef {
                    name: "minecraft:lava".to_owned(),
                },
                noise_router: BTreeMap::new(),
                material_rule: None,
            },
        );
        noise_settings.insert(
            "end".to_owned(),
            NoiseSettingsDef {
                sea_level: 0,
                noise: NoiseRangeDef {
                    min_y: 0,
                    height: 128,
                    size_horizontal: 1,
                    size_vertical: 1,
                },
                aquifers_enabled: false,
                ore_veins_enabled: false,
                default_block: BlockStateRef {
                    name: "minecraft:end_stone".to_owned(),
                },
                default_fluid: BlockStateRef {
                    name: "minecraft:air".to_owned(),
                },
                noise_router: BTreeMap::new(),
                material_rule: None,
            },
        );
        Self {
            noise_settings,
            biomes: BTreeMap::new(),
            placed_features: BTreeMap::new(),
            structures: BTreeMap::new(),
            noises: BTreeMap::new(),
            density_functions: BTreeMap::new(),
            material_rules: BTreeMap::new(),
            material_conditions: BTreeMap::new(),
            features: BTreeMap::new(),
            configured_carvers: BTreeMap::new(),
            block_tags: BTreeMap::new(),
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
    fn datapack_loads_extracted_server_worldgen_when_available() {
        let Ok(dir) = std::env::var("RADBYTE_VANILLA_DATAPACK_DIR") else {
            return;
        };
        let pack = VanillaDatapack::load_from_jar_or_fallback(Some(Path::new(&dir)));
        assert!(!pack.noises.is_empty(), "no noises loaded");
        assert!(
            !pack.density_functions.is_empty(),
            "no density functions loaded"
        );
        assert!(
            pack.noise_settings["overworld"]
                .noise_router
                .contains_key("final_density"),
            "overworld noise router missing final_density"
        );
        assert!(!pack.configured_carvers.is_empty(), "no carvers loaded");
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
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/material_rule/overworld/surface.json",
            br#"{"type": "minecraft:block", "result_state": "minecraft:stone"}"#,
        );
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/material_condition/on_floor.json",
            br#"{"type": "minecraft:stone_depth", "surface_type": "floor", "offset": 0, "add_surface_depth": false, "secondary_depth_range": 0}"#,
        );

        let nbt_root = NbtTag::Compound(BTreeMap::from([
            (
                "size".to_owned(),
                NbtTag::List(vec![NbtTag::Int(1), NbtTag::Int(1), NbtTag::Int(1)]),
            ),
            (
                "palette".to_owned(),
                NbtTag::List(vec![NbtTag::Compound(BTreeMap::from([
                    (
                        "id".to_owned(),
                        NbtTag::String("minecraft:oak_stairs".to_owned()),
                    ),
                    (
                        "properties".to_owned(),
                        NbtTag::Compound(BTreeMap::from([
                            ("facing".to_owned(), NbtTag::String("north".to_owned())),
                            ("half".to_owned(), NbtTag::String("bottom".to_owned())),
                        ])),
                    ),
                ]))]),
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
        let legacy_root = NbtTag::Compound(BTreeMap::from([
            (
                "size".to_owned(),
                NbtTag::List(vec![NbtTag::Int(1), NbtTag::Int(2), NbtTag::Int(1)]),
            ),
            (
                "palette".to_owned(),
                NbtTag::List(vec![NbtTag::Compound(BTreeMap::from([
                    (
                        "Name".to_owned(),
                        NbtTag::String("minecraft:oak_planks".to_owned()),
                    ),
                    (
                        "Properties".to_owned(),
                        NbtTag::Compound(BTreeMap::from([(
                            "axis".to_owned(),
                            NbtTag::String("y".to_owned()),
                        )])),
                    ),
                ]))]),
            ),
            (
                "blocks".to_owned(),
                NbtTag::List(vec![NbtTag::Compound(BTreeMap::from([
                    (
                        "pos".to_owned(),
                        NbtTag::List(vec![NbtTag::Int(0), NbtTag::Int(1), NbtTag::Int(0)]),
                    ),
                    ("state".to_owned(), NbtTag::Int(0)),
                ]))]),
            ),
        ]));
        let empty_root = NbtTag::Compound(BTreeMap::from([(
            "size".to_owned(),
            NbtTag::List(vec![NbtTag::Int(0), NbtTag::Int(0), NbtTag::Int(0)]),
        )]));
        let gzipped = |root: &NbtTag| {
            let mut raw_nbt = Vec::new();
            encode_named_nbt("", root, &mut raw_nbt).unwrap();
            let mut gz = GzEncoder::new(Vec::new(), Compression::default());
            gz.write_all(&raw_nbt).unwrap();
            gz.finish().unwrap()
        };
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/structure/test_box.nbt",
            &gzipped(&nbt_root),
        );
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/structure/legacy_box.nbt",
            &gzipped(&legacy_root),
        );
        // A template with no palette/blocks must not shadow the legacy placeholder.
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/structure/empty_box.nbt",
            &gzipped(&empty_root),
        );

        std::fs::write(&jar, &zip).unwrap();

        let pack = VanillaDatapack::load_from_jar_or_fallback(Some(&jar));
        assert!(pack.biomes.contains_key("plains"));
        assert!(
            pack.material_rules
                .contains_key("minecraft:overworld/surface")
        );
        assert!(pack.material_conditions.contains_key("minecraft:on_floor"));
        let tmpl = pack.structures.get("test_box").expect("test_box.nbt");
        assert_eq!(tmpl.size, [1, 1, 1]);
        assert_eq!(tmpl.palette, vec!["minecraft:oak_stairs"]);
        assert_eq!(
            tmpl.palette_properties,
            vec![BTreeMap::from([
                ("facing".to_owned(), "north".to_owned()),
                ("half".to_owned(), "bottom".to_owned()),
            ])]
        );
        assert_eq!(tmpl.blocks, vec![([0, 0, 0], 0)]);

        let legacy = pack.structures.get("legacy_box").expect("legacy_box.nbt");
        assert_eq!(legacy.size, [1, 2, 1]);
        assert_eq!(legacy.palette, vec!["minecraft:oak_planks"]);
        assert_eq!(
            legacy.palette_properties,
            vec![BTreeMap::from([("axis".to_owned(), "y".to_owned())])]
        );
        assert_eq!(legacy.blocks, vec![([0, 1, 0], 0)]);

        assert!(
            !pack.structures.contains_key("empty_box"),
            "empty templates must not suppress the legacy placeholder"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn datapack_loads_feature_json_and_biome_feature_lists() {
        let dir =
            std::env::temp_dir().join(format!("rad-datapack-features-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("server-26.3.jar");

        let mut zip = Vec::new();
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/biome/plains.json",
            br#"{"temperature": 0.8, "downfall": 0.4, "has_precipitation": true,
                  "features": [[], [], [], [], [], [], ["minecraft:ore_test"], []]}"#,
        );
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/feature/ore_test.json",
            br#"{"type": "minecraft:ore", "size": 3, "targets": []}"#,
        );
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/placed_feature/ore_test.json",
            br#"{"feature": "minecraft:ore_test", "placement": [{"type": "minecraft:count", "count": 1}]}"#,
        );
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/tags/block/ore_test.json",
            br##"{"values": ["minecraft:stone", "#minecraft:nested/ore_test_nested",
                              {"id": "minecraft:deepslate", "required": false}]}"##,
        );
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/tags/block/nested/ore_test_nested.json",
            br#"{"values": ["minecraft:granite"]}"#,
        );
        std::fs::write(&jar, &zip).unwrap();

        let pack = VanillaDatapack::load_from_jar_or_fallback(Some(&jar));
        let biome = pack.biomes.get("plains").expect("plains biome");
        assert_eq!(biome.features.len(), 8);
        assert_eq!(biome.features[6], vec!["minecraft:ore_test".to_owned()]);
        assert!(biome.features[0].is_empty());
        assert!(pack.features.contains_key("minecraft:ore_test"));
        assert!(pack.placed_features.contains_key("ore_test"));
        assert_eq!(
            pack.block_tags["minecraft:ore_test"],
            vec![
                "minecraft:stone".to_owned(),
                "#minecraft:nested/ore_test_nested".to_owned(),
                "minecraft:deepslate".to_owned(),
            ]
        );
        assert_eq!(
            pack.block_tags["minecraft:nested/ore_test_nested"],
            vec!["minecraft:granite".to_owned()]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn biome_carvers_deserialize_from_string_and_array() {
        let single: BiomeDef = serde_json::from_str(
            r#"{"temperature": 2.0, "downfall": 0.0, "carvers": "minecraft:nether_cave"}"#,
        )
        .unwrap();
        assert_eq!(single.carvers, vec!["minecraft:nether_cave".to_owned()]);

        let many: BiomeDef = serde_json::from_str(
            r#"{"temperature": 2.0, "downfall": 0.0,
                "carvers": ["minecraft:cave", "minecraft:cave_extra_underground", "minecraft:canyon"]}"#,
        )
        .unwrap();
        assert_eq!(
            many.carvers,
            vec![
                "minecraft:cave".to_owned(),
                "minecraft:cave_extra_underground".to_owned(),
                "minecraft:canyon".to_owned(),
            ]
        );

        let absent: BiomeDef =
            serde_json::from_str(r#"{"temperature": 0.8, "downfall": 0.4}"#).unwrap();
        assert!(absent.carvers.is_empty());
    }

    #[test]
    fn datapack_loads_configured_carvers_by_resource_path() {
        let dir = std::env::temp_dir().join(format!("rad-datapack-carver-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("server-26.3.jar");

        let mut zip = Vec::new();
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/carver/cave.json",
            br#"{"type": "minecraft:cave", "probability": 0.15}"#,
        );
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/carver/overworld/cave_extra_underground.json",
            br#"{"type": "minecraft:cave", "probability": 0.07}"#,
        );
        std::fs::write(&jar, &zip).unwrap();

        let pack = VanillaDatapack::load_from_jar_or_fallback(Some(&jar));
        assert_eq!(pack.configured_carvers.len(), 2);
        assert_eq!(
            pack.configured_carvers["minecraft:cave"]["probability"],
            serde_json::json!(0.15)
        );
        assert!(
            pack.configured_carvers
                .contains_key("minecraft:overworld/cave_extra_underground")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
