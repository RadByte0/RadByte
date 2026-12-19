//! Pure-Rust vanilla `server-26.3.jar` datapack loader (`data/minecraft/worldgen/` & `structure/*.nbt`).

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use flate2::read::{DeflateDecoder, GzDecoder};
use rad_core::protocol::nbt::{NbtTag, decode_named_nbt};
use serde::Deserialize;

/// Maximum decompressed size of a single datapack entry (plan 1.9, interim
/// shield until the density-graph refactor in 5.1).
///
/// Vanilla datapack JSON/NBT entries are far smaller than 16 MiB; anything
/// larger is treated as a zip bomb and skipped rather than expanded.
const MAX_ZIP_ENTRY_DECOMPRESSED_BYTES: u64 = 16 * 1024 * 1024;

/// Maximum sum of decompressed sizes of all entries kept from one archive.
const MAX_ZIP_TOTAL_DECOMPRESSED_BYTES: u64 = 64 * 1024 * 1024;

/// Maximum number of entries kept from one archive.
const MAX_ZIP_ENTRIES: usize = 4096;

/// Maximum compressed size of an archive read whole into memory.
///
/// Real `server-*.jar` files (including Mojang bundler JARs wrapping the
/// inner server JAR) are well under this; larger files are rejected before
/// reading instead of being loaded unbounded.
const MAX_COMPRESSED_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;

/// Maximum size of one uncompressed file in an extracted datapack directory.
const MAX_PACK_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// Maximum decompressed size of a gzipped structure template.
const MAX_STRUCTURE_NBT_DECOMPRESSED_BYTES: u64 = 16 * 1024 * 1024;

/// Upper bound on noise octaves allocated from a `worldgen/noise/*.json`.
///
/// Vanilla noises use well under 32 octaves, so clamping (instead of
/// erroring) keeps real datapacks compatible while a hostile
/// `octave_count` cannot force a huge allocation. The cap is applied in
/// [`NoiseDef::amplitudes`] to both the legacy list and the generated one.
const MAX_OCTAVE_COUNT: usize = 32;

/// Maximum nesting depth accepted for any worldgen JSON entry.
///
/// Vanilla files nest a handful of levels (a density tree or a structure
/// placement is well under ten); a hostile entry with thousands of nested
/// arrays is skipped instead of being walked.
const MAX_JSON_DEPTH: usize = 64;

/// Maximum weighted structure entries kept from one structure set.
const MAX_STRUCTURE_SET_ENTRIES: usize = 256;

/// Maximum entries kept from one multi-noise parameter list.
const MAX_PARAMETER_LIST_ENTRIES: usize = 4096;

/// Maximum dimensions kept from one world preset.
const MAX_PRESET_DIMENSIONS: usize = 64;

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
            // Clamp, don't error, so datapacks stay compatible (see
            // `MAX_OCTAVE_COUNT`).
            return amplitudes.iter().copied().take(MAX_OCTAVE_COUNT).collect();
        }
        let base = self.base_amplitude.unwrap_or(1.0);
        let modifiers = self.amplitude_modifiers.as_deref();
        // Without an explicit count vanilla treats the noise as a single octave;
        // absent modifiers leave the base amplitude unchanged. The count is
        // clamped to `MAX_OCTAVE_COUNT` either way.
        let count = self
            .octave_count
            .unwrap_or_else(|| modifiers.map_or(1, <[f64]>::len))
            .min(MAX_OCTAVE_COUNT);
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

/// One weighted structure entry of a `worldgen/structure_set/*.json`.
#[derive(Debug, Clone, Deserialize)]
pub struct WeightedStructureDef {
    /// Structure id (`minecraft:village_plains`).
    pub structure: String,
    /// Selection weight inside the set (vanilla default 1).
    #[serde(default = "default_one_i32")]
    pub weight: i32,
}

fn default_one_i32() -> i32 {
    1
}

/// Concentric-ring exclusion of one structure set against another.
#[derive(Debug, Clone, Deserialize)]
pub struct ExclusionZoneDef {
    /// Ring radius in chunks around `other_set` starts.
    #[serde(default)]
    pub chunk_count: i32,
    /// Structure set id that owns the exclusion ring.
    #[serde(default)]
    pub other_set: String,
}

/// Placement of a structure set (`random_spread`, `concentric_rings`, ...).
///
/// Every field is optional so an unknown or partial placement still parses:
/// consumers only use the fields their placement type defines and fall back
/// to the built-in tables when `spacing`/`separation` are absent.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct StructurePlacementDef {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub salt: u32,
    #[serde(default)]
    pub spacing: Option<i32>,
    #[serde(default)]
    pub separation: Option<i32>,
    /// `linear` or `triangular` random spread.
    #[serde(default)]
    pub spread_type: Option<String>,
    #[serde(default)]
    pub frequency_reduction_method: Option<String>,
    #[serde(default)]
    pub frequency: Option<f32>,
    /// Block offset inside the start chunk (`[x, y, z]`).
    #[serde(default)]
    pub locate_offset: Option<[i32; 3]>,
    #[serde(default)]
    pub exclusion_zone: Option<ExclusionZoneDef>,
}

/// One `worldgen/structure_set/*.json`: a weighted structure list plus its
/// placement grid.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct StructureSetDef {
    #[serde(default)]
    pub structures: Vec<WeightedStructureDef>,
    #[serde(default)]
    pub placement: StructurePlacementDef,
}

/// A `biomes` field written as one id/tag or a list of them.
#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
pub enum BiomeListDef {
    /// A single biome id or `#tag` reference.
    One(String),
    /// Several biome ids / `#tag` references.
    Many(Vec<String>),
}

impl BiomeListDef {
    /// Entries in file order, tags kept with their leading `#`.
    #[must_use]
    pub fn entries(&self) -> Vec<&str> {
        match self {
            Self::One(entry) => vec![entry.as_str()],
            Self::Many(entries) => entries.iter().map(String::as_str).collect(),
        }
    }
}

/// One `worldgen/structure/*.json`: type, biome binding and spawn overrides.
///
/// Kept separate from [`VanillaDatapack::structures`], which holds the
/// `structure/*.nbt` templates.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct StructureDef {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub biomes: Option<BiomeListDef>,
    #[serde(default)]
    pub step: Option<String>,
    #[serde(default)]
    pub terrain_adaptation: Option<String>,
    #[serde(default)]
    pub spawn_overrides: BTreeMap<String, serde_json::Value>,
}

/// One `worldgen/dimension_type/*.json`.
///
/// Only the fields RadByte models are typed; the rest of the vanilla file is
/// ignored (`serde` ignores unknown fields), so a version adding a field keeps
/// loading.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DimensionTypeDef {
    #[serde(default)]
    pub min_y: Option<i32>,
    #[serde(default)]
    pub height: Option<i32>,
    #[serde(default)]
    pub logical_height: Option<i32>,
    #[serde(default)]
    pub coordinate_scale: Option<f64>,
    #[serde(default)]
    pub has_skylight: Option<bool>,
    #[serde(default)]
    pub has_ceiling: Option<bool>,
    #[serde(default)]
    pub ultrawarm: Option<bool>,
    #[serde(default)]
    pub natural: Option<bool>,
    #[serde(default)]
    pub ambient_light: Option<f32>,
    #[serde(default)]
    pub piglin_safe: Option<bool>,
    #[serde(default)]
    pub bed_works: Option<bool>,
    #[serde(default)]
    pub respawn_anchor_works: Option<bool>,
    #[serde(default)]
    pub has_raids: Option<bool>,
    #[serde(default)]
    pub infiniburn: Option<String>,
    #[serde(default)]
    pub effects: Option<String>,
    #[serde(default)]
    pub monster_spawn_light_level: Option<serde_json::Value>,
    #[serde(default)]
    pub monster_spawn_block_light_limit: Option<i32>,
}

/// Biome source of a dimension generator.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BiomeSourceDef {
    #[serde(rename = "type", default)]
    pub kind: String,
    /// Preset parameter-list id for `minecraft:multi_noise`.
    #[serde(default)]
    pub preset: Option<String>,
    /// Inline biome entries (parameter list for multi-noise, id list for
    /// fixed sources).
    #[serde(default)]
    pub biomes: Option<serde_json::Value>,
}

/// Generator of a `worldgen/dimension/*.json`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DimensionGeneratorDef {
    /// `minecraft:noise`, `minecraft:flat` or `minecraft:debug`.
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub biome_source: Option<BiomeSourceDef>,
    /// Noise-settings reference (noise generator) or the flat settings object.
    #[serde(default)]
    pub settings: Option<serde_json::Value>,
}

/// One `worldgen/dimension/*.json`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct DimensionDef {
    /// `worldgen/dimension_type` reference.
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub generator: Option<DimensionGeneratorDef>,
}

/// One `worldgen/world_preset/*.json`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct WorldPresetDef {
    #[serde(default)]
    pub dimensions: BTreeMap<String, DimensionDef>,
}

/// One entry of a multi-noise parameter list.
#[derive(Debug, Clone, Deserialize)]
pub struct MultiNoiseParameterEntry {
    /// Biome id (`minecraft:plains`).
    pub biome: String,
    /// Six climate spans plus `offset`, kept as JSON for the biome table.
    #[serde(default)]
    pub parameters: serde_json::Value,
}

/// One `worldgen/multi_noise_biome_source_parameter_list/*.json`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MultiNoiseParameterListDef {
    #[serde(default)]
    pub biomes: Vec<MultiNoiseParameterEntry>,
}

impl MultiNoiseParameterListDef {
    /// Renders the list in the `biome_parameters` report shape consumed by
    /// [`crate::world_core::worldgen::vanilla::biome::OverworldBiomeTable::from_report_json`].
    #[must_use]
    pub fn to_report_json(&self) -> serde_json::Value {
        serde_json::json!({
            "biomes": self
                .biomes
                .iter()
                .map(|entry| serde_json::json!({
                    "biome": entry.biome,
                    "parameters": entry.parameters,
                }))
                .collect::<Vec<_>>(),
        })
    }
}

/// `minecraft:`-qualifies `id` unless it already has a namespace.
fn resource_key(id: &str) -> String {
    if id.contains(':') {
        id.to_owned()
    } else {
        format!("minecraft:{id}")
    }
}

/// Whether every nested container in `root` is at most `max` levels deep.
///
/// Iterative so a hostile deeply nested document cannot overflow the stack.
fn json_depth_within(root: &serde_json::Value, max: usize) -> bool {
    let mut stack = vec![(root, 1_usize)];
    while let Some((value, depth)) = stack.pop() {
        if depth > max {
            return false;
        }
        match value {
            serde_json::Value::Array(items) => {
                stack.extend(items.iter().map(|item| (item, depth + 1)));
            }
            serde_json::Value::Object(map) => {
                stack.extend(map.values().map(|item| (item, depth + 1)));
            }
            _ => {}
        }
    }
    true
}

/// Parses one worldgen JSON entry under the depth bound, warning and
/// returning `None` on malformed JSON, excessive nesting or a type mismatch.
fn parse_bounded<T: serde::de::DeserializeOwned>(bytes: &[u8], what: &str) -> Option<T> {
    let value: serde_json::Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(error) => {
            tracing::warn!(entry = what, %error, "skipping malformed worldgen JSON");
            return None;
        }
    };
    if !json_depth_within(&value, MAX_JSON_DEPTH) {
        tracing::warn!(
            entry = what,
            max_depth = MAX_JSON_DEPTH,
            "skipping over-nested worldgen JSON"
        );
        return None;
    }
    match serde_json::from_value(value) {
        Ok(parsed) => Some(parsed),
        Err(error) => {
            tracing::warn!(entry = what, %error, "skipping mistyped worldgen JSON");
            None
        }
    }
}

/// Truncates `entries` to `max`, warning when data was dropped.
fn cap_entries<T>(entries: &mut Vec<T>, max: usize, what: &str) {
    if entries.len() > max {
        tracing::warn!(
            entry = what,
            kept = max,
            dropped = entries.len() - max,
            "truncating oversized worldgen registry entry"
        );
        entries.truncate(max);
    }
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

#[derive(Debug, Clone, PartialEq)]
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
    /// Block entities as `([x, y, z], NBT compound)` from each block entry's
    /// `nbt` field. The compound usually carries the block entity `id` and,
    /// for data markers, a `LootTable` (and optionally `LootTableSeed`).
    pub block_entities: Vec<([i32; 3], NbtTag)>,
}

impl StructureTemplate {
    /// Parses a gzipped vanilla `structure/*.nbt` template.
    #[must_use]
    pub fn from_gzipped_nbt(bytes: &[u8]) -> Option<Self> {
        let raw =
            read_capped_to_end(GzDecoder::new(bytes), MAX_STRUCTURE_NBT_DECOMPRESSED_BYTES).ok()?;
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
        let mut block_entities = Vec::new();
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
                    if let Some(nbt @ NbtTag::Compound(_)) = b.get("nbt") {
                        block_entities.push(([*x, *y, *z], nbt.clone()));
                    }
                }
            }
        }
        Some(Self {
            size,
            palette,
            palette_properties,
            blocks,
            block_entities,
        })
    }
}

/// Reads `reader` to the end, but never more than `limit + 1` bytes, and
/// errors when the data exceeds `limit` instead of expanding unboundedly.
fn read_capped_to_end<R: Read>(reader: R, limit: u64) -> std::io::Result<Vec<u8>> {
    let mut buf = Vec::new();
    reader.take(limit.saturating_add(1)).read_to_end(&mut buf)?;
    if buf.len() as u64 > limit {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("decompressed data exceeds {limit}-byte cap"),
        ));
    }
    Ok(buf)
}

/// Decodes one zip entry into `out`, charging `remaining_total` (the archive
/// total-decompressed budget) and refusing entries over `per_entry_limit`.
/// Oversized or corrupt entries are skipped, matching the previous
/// skip-on-error behaviour of this loader.
fn decode_zip_payload(
    out: &mut BTreeMap<String, Vec<u8>>,
    name: &str,
    method: u16,
    payload: &[u8],
    per_entry_limit: u64,
    remaining_total: &mut u64,
) {
    let limit = (*remaining_total).min(per_entry_limit);
    if method == 0 {
        if payload.len() as u64 > limit {
            return;
        }
        *remaining_total -= payload.len() as u64;
        out.insert(name.to_owned(), payload.to_vec());
    } else if method == 8
        && let Ok(decompressed) = read_capped_to_end(DeflateDecoder::new(payload), limit)
    {
        *remaining_total -= decompressed.len() as u64;
        out.insert(name.to_owned(), decompressed);
    }
}

fn read_zip_local_headers(
    data: &[u8],
    prefix: &str,
    per_entry_limit: u64,
    total_limit: u64,
    max_entries: usize,
) -> BTreeMap<String, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut remaining_total = total_limit;
    let mut seen_entries = 0_usize;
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
            seen_entries += 1;
            if seen_entries > max_entries {
                break;
            }
            decode_zip_payload(
                &mut out,
                name,
                method,
                &data[data_start..data_end],
                per_entry_limit,
                &mut remaining_total,
            );
        }
        off = data_end;
    }
    out
}

/// Reads entries matching `prefix` from a ZIP/JAR byte slice under the
/// default datapack caps ([`MAX_ZIP_ENTRY_DECOMPRESSED_BYTES`],
/// [`MAX_ZIP_TOTAL_DECOMPRESSED_BYTES`], [`MAX_ZIP_ENTRIES`]).
fn read_zip_bytes(data: &[u8], prefix: &str) -> BTreeMap<String, Vec<u8>> {
    read_zip_bytes_with_limits(
        data,
        prefix,
        MAX_ZIP_ENTRY_DECOMPRESSED_BYTES,
        MAX_ZIP_TOTAL_DECOMPRESSED_BYTES,
        MAX_ZIP_ENTRIES,
    )
}

/// Reads entries matching `prefix` from a ZIP/JAR byte slice using the ZIP Central Directory
/// (supporting entries with data descriptors where local-header sizes are zero), falling back
/// to local-header scanning for minimal synthetic ZIPs without an EOCD record.
///
/// Entries expanding beyond `per_entry_limit`, beyond the running
/// `total_limit` budget, or past `max_entries` matching entries are skipped.
fn read_zip_bytes_with_limits(
    data: &[u8],
    prefix: &str,
    per_entry_limit: u64,
    total_limit: u64,
    max_entries: usize,
) -> BTreeMap<String, Vec<u8>> {
    if data.len() < 22 {
        return read_zip_local_headers(data, prefix, per_entry_limit, total_limit, max_entries);
    }
    let min_eocd = data.len().saturating_sub(65_557);
    let Some(eocd_off) = (min_eocd..=data.len() - 22)
        .rev()
        .find(|&i| data[i..i + 4] == [0x50, 0x4B, 0x05, 0x06])
    else {
        return read_zip_local_headers(data, prefix, per_entry_limit, total_limit, max_entries);
    };
    let mut out = BTreeMap::new();
    let mut remaining_total = total_limit;
    let mut seen_entries = 0_usize;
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
                seen_entries += 1;
                if seen_entries > max_entries {
                    break;
                }
                decode_zip_payload(
                    &mut out,
                    name,
                    method,
                    &data[data_start..data_end],
                    per_entry_limit,
                    &mut remaining_total,
                );
            }
        }
        off = next_off;
    }
    out
}

/// Reads entries matching `prefix` from a ZIP/JAR file using pure Rust (stored + Deflate).
///
/// The compressed file is size-checked via metadata (and again while
/// reading) against `MAX_COMPRESSED_ARCHIVE_BYTES` before it is loaded
/// into memory; an oversized archive is an error.
pub fn read_jar_entries(
    jar_path: &Path,
    prefix: &str,
) -> std::io::Result<BTreeMap<String, Vec<u8>>> {
    if std::fs::metadata(jar_path)?.len() > MAX_COMPRESSED_ARCHIVE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("archive exceeds {MAX_COMPRESSED_ARCHIVE_BYTES}-byte cap"),
        ));
    }
    let data = read_capped_to_end(std::fs::File::open(jar_path)?, MAX_COMPRESSED_ARCHIVE_BYTES)?;
    Ok(read_zip_bytes(&data, prefix))
}

fn read_pack_entries(path: &Path) -> Option<BTreeMap<String, Vec<u8>>> {
    if path.is_dir() {
        let mut out = BTreeMap::new();
        let mut total_bytes = 0_u64;
        let mut stack = vec![path.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).ok()? {
                let entry = entry.ok()?;
                let entry_path = entry.path();
                if entry_path.is_dir() {
                    stack.push(entry_path);
                    continue;
                }
                // Skip (rather than load) files over the per-file cap, and
                // stop once the entry/total caps for the pack are reached.
                if out.len() >= MAX_ZIP_ENTRIES {
                    return Some(out);
                }
                let metadata = match entry.metadata() {
                    Ok(metadata) => metadata,
                    Err(_) => continue,
                };
                if metadata.len() > MAX_PACK_FILE_BYTES
                    || total_bytes.saturating_add(metadata.len()) > MAX_ZIP_TOTAL_DECOMPRESSED_BYTES
                {
                    continue;
                }
                let name = entry_path
                    .strip_prefix(path)
                    .ok()?
                    .to_string_lossy()
                    .replace('\\', "/");
                let bytes = match read_capped_to_end(
                    std::fs::File::open(&entry_path).ok()?,
                    MAX_PACK_FILE_BYTES,
                ) {
                    Ok(bytes) => bytes,
                    Err(_) => continue,
                };
                if total_bytes.saturating_add(bytes.len() as u64) > MAX_ZIP_TOTAL_DECOMPRESSED_BYTES
                {
                    continue;
                }
                total_bytes += bytes.len() as u64;
                out.insert(name, bytes);
            }
        }
        Some(out)
    } else if path.is_file() {
        if std::fs::metadata(path).ok()?.len() > MAX_COMPRESSED_ARCHIVE_BYTES {
            return None;
        }
        let data = read_capped_to_end(
            std::fs::File::open(path).ok()?,
            MAX_COMPRESSED_ARCHIVE_BYTES,
        )
        .ok()?;
        let direct = read_zip_bytes(&data, "data/minecraft/");
        if !direct.is_empty() {
            return Some(direct);
        }
        // Mojang bundler JARs store the actual server JAR under META-INF/versions/.
        // That inner JAR is a whole archive, so it is exempt from the
        // per-entry datapack cap but still bounded by the archive cap;
        // its own `data/minecraft/` entries use the normal caps below.
        let nested = read_zip_bytes_with_limits(
            &data,
            "META-INF/versions/",
            MAX_COMPRESSED_ARCHIVE_BYTES,
            MAX_COMPRESSED_ARCHIVE_BYTES,
            MAX_ZIP_ENTRIES,
        );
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
    /// Kept as raw JSON; [`crate::world_core::worldgen::vanilla::carver::parse_configured_carver`]
    /// turns each entry into a typed carver configuration.
    pub configured_carvers: BTreeMap<String, serde_json::Value>,
    /// `tags/block/**/*.json` keyed by `minecraft:<path>`.
    ///
    /// Values are block names or `#tag` references; nested references are
    /// resolved (with cycle protection) by the feature pipeline.
    pub block_tags: BTreeMap<String, Vec<String>>,
    /// `worldgen/structure_set/*.json` keyed by `minecraft:<path>`.
    pub structure_sets: BTreeMap<String, StructureSetDef>,
    /// `worldgen/structure/*.json` keyed by `minecraft:<path>`.
    ///
    /// Distinct from [`Self::structures`], which holds the `structure/*.nbt`
    /// templates.
    pub structure_defs: BTreeMap<String, StructureDef>,
    /// `tags/worldgen/biome/**/*.json` keyed by `minecraft:<path>`
    /// (for example `minecraft:has_structure/village_plains`).
    pub structure_biome_tags: BTreeMap<String, Vec<String>>,
    /// `worldgen/dimension_type/*.json` keyed by `minecraft:<path>`.
    pub dimension_types: BTreeMap<String, DimensionTypeDef>,
    /// `worldgen/dimension/*.json` keyed by `minecraft:<path>`.
    pub dimensions: BTreeMap<String, DimensionDef>,
    /// `worldgen/world_preset/*.json` keyed by `minecraft:<path>`.
    pub world_presets: BTreeMap<String, WorldPresetDef>,
    /// `worldgen/multi_noise_biome_source_parameter_list/*.json` keyed by
    /// `minecraft:<path>`.
    pub multi_noise_parameter_lists: BTreeMap<String, MultiNoiseParameterListDef>,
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
                // Templates without any placeable block match nothing useful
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
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/tags/worldgen/biome/")
                .and_then(|s| s.strip_suffix(".json"))
            {
                // `has_structure/*` tags bind structures to biomes; other
                // worldgen biome tags are harmless to keep under their path.
                if let Some(def) = parse_bounded::<BlockTagDef>(&bytes, &name) {
                    pack.structure_biome_tags
                        .insert(format!("minecraft:{key}"), def.member_ids());
                }
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/structure_set/")
                .and_then(|s| s.strip_suffix(".json"))
            {
                if let Some(mut def) = parse_bounded::<StructureSetDef>(&bytes, &name) {
                    cap_entries(
                        &mut def.structures,
                        MAX_STRUCTURE_SET_ENTRIES,
                        "structure set entries",
                    );
                    pack.structure_sets.insert(format!("minecraft:{key}"), def);
                }
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/structure/")
                .and_then(|s| s.strip_suffix(".json"))
            {
                if let Some(def) = parse_bounded::<StructureDef>(&bytes, &name) {
                    pack.structure_defs.insert(format!("minecraft:{key}"), def);
                }
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/dimension_type/")
                .and_then(|s| s.strip_suffix(".json"))
            {
                if let Some(def) = parse_bounded::<DimensionTypeDef>(&bytes, &name) {
                    pack.dimension_types.insert(format!("minecraft:{key}"), def);
                }
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/dimension/")
                .and_then(|s| s.strip_suffix(".json"))
            {
                if let Some(def) = parse_bounded::<DimensionDef>(&bytes, &name) {
                    pack.dimensions.insert(format!("minecraft:{key}"), def);
                }
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/world_preset/")
                .and_then(|s| s.strip_suffix(".json"))
            {
                if let Some(mut def) = parse_bounded::<WorldPresetDef>(&bytes, &name) {
                    while def.dimensions.len() > MAX_PRESET_DIMENSIONS {
                        if let Some(last) = def.dimensions.keys().next_back().cloned() {
                            tracing::warn!(
                                entry = %name,
                                dimension = %last,
                                "dropping dimension beyond world preset cap"
                            );
                            def.dimensions.remove(&last);
                        }
                    }
                    pack.world_presets.insert(format!("minecraft:{key}"), def);
                }
            } else if let Some(key) = name
                .strip_prefix("data/minecraft/worldgen/multi_noise_biome_source_parameter_list/")
                .and_then(|s| s.strip_suffix(".json"))
                && let Some(mut def) = parse_bounded::<MultiNoiseParameterListDef>(&bytes, &name)
            {
                cap_entries(
                    &mut def.biomes,
                    MAX_PARAMETER_LIST_ENTRIES,
                    "multi-noise parameter entries",
                );
                pack.multi_noise_parameter_lists
                    .insert(format!("minecraft:{key}"), def);
            }
        }
        pack
    }

    /// Looks up `worldgen/structure_set/<id>` (a `minecraft:`-less id is
    /// qualified).
    #[must_use]
    pub fn structure_set(&self, id: &str) -> Option<&StructureSetDef> {
        self.structure_sets.get(&resource_key(id))
    }

    /// Looks up `worldgen/structure/<id>`.
    #[must_use]
    pub fn structure_def(&self, id: &str) -> Option<&StructureDef> {
        self.structure_defs.get(&resource_key(id))
    }

    /// Members of a biome tag such as `#minecraft:has_structure/village_plains`
    /// (the leading `#` is optional).
    #[must_use]
    pub fn structure_biome_tag(&self, id: &str) -> Option<&[String]> {
        self.structure_biome_tags
            .get(&resource_key(id.trim_start_matches('#')))
            .map(Vec::as_slice)
    }

    /// Looks up `worldgen/dimension_type/<id>`.
    #[must_use]
    pub fn dimension_type(&self, id: &str) -> Option<&DimensionTypeDef> {
        self.dimension_types.get(&resource_key(id))
    }

    /// Looks up `worldgen/dimension/<id>`.
    #[must_use]
    pub fn dimension(&self, id: &str) -> Option<&DimensionDef> {
        self.dimensions.get(&resource_key(id))
    }

    /// Dimension type referenced by a dimension's `type` field.
    #[must_use]
    pub fn dimension_type_for(&self, dimension: &str) -> Option<&DimensionTypeDef> {
        let def = self.dimension(dimension)?;
        self.dimension_type(def.kind.as_deref()?)
    }

    /// Looks up `worldgen/world_preset/<id>`.
    #[must_use]
    pub fn world_preset(&self, id: &str) -> Option<&WorldPresetDef> {
        self.world_presets.get(&resource_key(id))
    }

    /// Looks up `worldgen/multi_noise_biome_source_parameter_list/<id>`.
    #[must_use]
    pub fn multi_noise_parameter_list(&self, id: &str) -> Option<&MultiNoiseParameterListDef> {
        self.multi_noise_parameter_lists.get(&resource_key(id))
    }

    /// Biome parameter report for `dimension`, in the shape accepted by
    /// [`crate::world_core::worldgen::vanilla::biome::OverworldBiomeTable::from_report_json`].
    ///
    /// Resolves a multi-noise preset reference, or wraps an inline `biomes`
    /// list. Returns `None` when the dimension has no biome source or the
    /// source carries neither a preset nor inline biomes.
    #[must_use]
    pub fn biome_parameter_report(&self, dimension: &str) -> Option<serde_json::Value> {
        let source = self
            .dimension(dimension)?
            .generator
            .as_ref()?
            .biome_source
            .as_ref()?;
        if let Some(preset) = &source.preset {
            return self
                .multi_noise_parameter_list(preset)
                .map(MultiNoiseParameterListDef::to_report_json);
        }
        let biomes = source.biomes.as_ref()?;
        Some(serde_json::json!({ "biomes": biomes }))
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
            structure_sets: BTreeMap::new(),
            structure_defs: BTreeMap::new(),
            structure_biome_tags: BTreeMap::new(),
            dimension_types: BTreeMap::new(),
            dimensions: BTreeMap::new(),
            world_presets: BTreeMap::new(),
            multi_noise_parameter_lists: BTreeMap::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::{DeflateEncoder, GzEncoder};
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

    fn write_deflated_zip_entry(buf: &mut Vec<u8>, name: &str, payload: &[u8]) {
        let mut encoder = DeflateEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(payload).unwrap();
        let compressed = encoder.finish().unwrap();
        buf.extend_from_slice(&[0x50, 0x4B, 0x03, 0x04]);
        buf.extend_from_slice(&20_u16.to_le_bytes());
        buf.extend_from_slice(&0_u16.to_le_bytes());
        buf.extend_from_slice(&8_u16.to_le_bytes());
        buf.extend_from_slice(&0_u16.to_le_bytes());
        buf.extend_from_slice(&0_u16.to_le_bytes());
        buf.extend_from_slice(&0_u32.to_le_bytes());
        buf.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(name.len() as u16).to_le_bytes());
        buf.extend_from_slice(&0_u16.to_le_bytes());
        buf.extend_from_slice(name.as_bytes());
        buf.extend_from_slice(&compressed);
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
                    (
                        "nbt".to_owned(),
                        NbtTag::Compound(BTreeMap::from([
                            (
                                "id".to_owned(),
                                NbtTag::String("minecraft:chest".to_owned()),
                            ),
                            (
                                "LootTable".to_owned(),
                                NbtTag::String("minecraft:chests/test".to_owned()),
                            ),
                        ])),
                    ),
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
        // A template with no palette/blocks must not be registered.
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
        assert_eq!(
            tmpl.block_entities,
            vec![(
                [0, 0, 0],
                NbtTag::Compound(BTreeMap::from([
                    (
                        "id".to_owned(),
                        NbtTag::String("minecraft:chest".to_owned())
                    ),
                    (
                        "LootTable".to_owned(),
                        NbtTag::String("minecraft:chests/test".to_owned())
                    ),
                ]))
            )]
        );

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
            "empty templates must not be registered"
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

    #[test]
    fn capped_reader_errors_beyond_limit_instead_of_expanding() {
        // Gzipped zeros expand a lot from a tiny payload; the capped reader
        // (also used for structure NBT) must error past the limit.
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&vec![0_u8; 4096]).unwrap();
        let gzipped = encoder.finish().unwrap();
        assert!(read_capped_to_end(GzDecoder::new(&gzipped[..]), 1024).is_err());
        assert_eq!(read_capped_to_end(&b"abc"[..], 3).unwrap(), b"abc".to_vec());
        assert!(read_capped_to_end(&b"abcd"[..], 3).is_err());
    }

    #[test]
    fn zip_caps_skip_entries_over_per_entry_total_and_count_limits() {
        let mut zip = Vec::new();
        // Tiny compressed, but expands to 4096 bytes.
        write_deflated_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/biome/bomb.json",
            &vec![0_u8; 4096],
        );
        for name in ["a", "b", "c"] {
            write_stored_zip_entry(
                &mut zip,
                &format!("data/minecraft/worldgen/biome/{name}.json"),
                &vec![b'x'; 800],
            );
        }

        // Per-entry cap: the deflated bomb is skipped, small entries stay.
        let out = read_zip_bytes_with_limits(&zip, "data/minecraft/", 1024, 64 * 1024, 4096);
        assert!(!out.contains_key("data/minecraft/worldgen/biome/bomb.json"));
        assert!(out.contains_key("data/minecraft/worldgen/biome/a.json"));

        // Total cap: only entries fitting the remaining budget are kept.
        let out = read_zip_bytes_with_limits(&zip, "data/minecraft/", 8192, 1600, 4096);
        assert!(!out.contains_key("data/minecraft/worldgen/biome/bomb.json"));
        assert!(out.contains_key("data/minecraft/worldgen/biome/a.json"));
        assert!(out.contains_key("data/minecraft/worldgen/biome/b.json"));
        assert!(!out.contains_key("data/minecraft/worldgen/biome/c.json"));

        // Entry-count cap: at most `max_entries` matching entries are read.
        let out = read_zip_bytes_with_limits(&zip, "data/minecraft/", 8192, 64 * 1024, 2);
        assert!(out.contains_key("data/minecraft/worldgen/biome/a.json"));
        assert!(!out.contains_key("data/minecraft/worldgen/biome/b.json"));
    }

    #[test]
    fn octave_count_is_clamped_to_max() {
        let def = NoiseDef {
            octave_count: Some(1_000_000),
            ..NoiseDef::default()
        };
        assert_eq!(def.amplitudes().len(), MAX_OCTAVE_COUNT);

        let def = NoiseDef {
            amplitudes: Some(vec![1.0; 100]),
            ..NoiseDef::default()
        };
        assert_eq!(def.amplitudes().len(), MAX_OCTAVE_COUNT);

        // Ordinary counts are unaffected.
        let def = NoiseDef {
            octave_count: Some(3),
            base_amplitude: Some(2.0),
            amplitude_modifiers: Some(vec![0.5, 0.25]),
            ..NoiseDef::default()
        };
        assert_eq!(def.amplitudes(), vec![1.0, 0.5, 2.0]);
    }

    #[test]
    fn datapack_directory_skips_oversize_files() {
        let dir =
            std::env::temp_dir().join(format!("rad-datapack-oversize-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let biome_dir = dir.join("data/minecraft/worldgen/biome");
        std::fs::create_dir_all(&biome_dir).unwrap();
        std::fs::write(
            biome_dir.join("plains.json"),
            br#"{"temperature": 0.8, "downfall": 0.4}"#,
        )
        .unwrap();
        // Sparse oversize file: over the per-file cap by metadata alone.
        std::fs::File::create(biome_dir.join("huge.json"))
            .unwrap()
            .set_len(MAX_PACK_FILE_BYTES + 1)
            .unwrap();

        let pack = VanillaDatapack::load_from_jar_or_fallback(Some(&dir));
        assert!(pack.biomes.contains_key("plains"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn datapack_loads_structure_sets_structures_and_biome_tags() {
        let dir =
            std::env::temp_dir().join(format!("rad-datapack-structures-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("server-26.3.jar");

        let mut zip = Vec::new();
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/structure_set/village.json",
            br#"{"structures": [{"structure": "minecraft:village_plains", "weight": 2},
                                  {"structure": "minecraft:village_desert", "weight": 1}],
                 "placement": {"type": "minecraft:random_spread", "spacing": 34,
                               "separation": 8, "salt": 10387312,
                               "spread_type": "linear"}}"#,
        );
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/structure/village_plains.json",
            br##"{"type": "minecraft:jigsaw",
                    "biomes": "#minecraft:has_structure/village_plains",
                    "step": "surface_structures",
                    "terrain_adaptation": "beard_thin",
                    "spawn_overrides": {}}"##,
        );
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/tags/worldgen/biome/has_structure/village_plains.json",
            br#"{"values": ["minecraft:plains", "minecraft:meadow"]}"#,
        );
        std::fs::write(&jar, &zip).unwrap();

        let pack = VanillaDatapack::load_from_jar_or_fallback(Some(&jar));
        let set = pack
            .structure_set("minecraft:village")
            .expect("village structure set");
        assert_eq!(set.placement.spacing, Some(34));
        assert_eq!(set.placement.separation, Some(8));
        assert_eq!(set.placement.salt, 10387312);
        assert_eq!(set.placement.spread_type.as_deref(), Some("linear"));
        assert_eq!(set.structures.len(), 2);
        assert_eq!(set.structures[0].structure, "minecraft:village_plains");
        assert_eq!(set.structures[0].weight, 2);

        let def = pack
            .structure_def("minecraft:village_plains")
            .expect("village structure definition");
        assert_eq!(def.kind, "minecraft:jigsaw");
        assert_eq!(def.step.as_deref(), Some("surface_structures"));
        assert_eq!(
            def.biomes.as_ref().expect("biomes").entries(),
            vec!["#minecraft:has_structure/village_plains"]
        );
        assert_eq!(
            pack.structure_biome_tag("#minecraft:has_structure/village_plains"),
            Some(["minecraft:plains".to_owned(), "minecraft:meadow".to_owned()].as_slice())
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn datapack_loads_dimension_graph_and_biome_parameter_list() {
        let dir =
            std::env::temp_dir().join(format!("rad-datapack-dimensions-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("server-26.3.jar");

        let mut zip = Vec::new();
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/dimension_type/overworld.json",
            br#"{"min_y": -64, "height": 384, "logical_height": 384,
                  "coordinate_scale": 1.0, "has_skylight": true, "has_ceiling": false}"#,
        );
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/dimension/overworld.json",
            br#"{"type": "minecraft:overworld",
                  "generator": {"type": "minecraft:noise",
                                "biome_source": {"type": "minecraft:multi_noise",
                                                 "preset": "minecraft:overworld"},
                                "settings": "minecraft:overworld"}}"#,
        );
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/world_preset/normal.json",
            br#"{"dimensions": {"minecraft:overworld":
                    {"type": "minecraft:overworld",
                     "generator": {"type": "minecraft:noise",
                                   "biome_source": {"type": "minecraft:multi_noise",
                                                    "preset": "minecraft:overworld"},
                                   "settings": "minecraft:overworld"}}}}"#,
        );
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/multi_noise_biome_source_parameter_list/overworld.json",
            br#"{"biomes": [{"biome": "minecraft:plains",
                              "parameters": {"temperature": [-1.0, 1.0],
                                             "humidity": [-1.0, 1.0],
                                             "continentalness": [-1.0, 1.0],
                                             "erosion": [-1.0, 1.0],
                                             "depth": [0.0, 1.0],
                                             "weirdness": [-1.0, 1.0],
                                             "offset": 0.0}}]}"#,
        );
        std::fs::write(&jar, &zip).unwrap();

        let pack = VanillaDatapack::load_from_jar_or_fallback(Some(&jar));
        let dimension_type = pack
            .dimension_type_for("minecraft:overworld")
            .expect("overworld dimension type");
        assert_eq!(dimension_type.min_y, Some(-64));
        assert_eq!(dimension_type.height, Some(384));
        assert_eq!(dimension_type.logical_height, Some(384));
        assert_eq!(dimension_type.coordinate_scale, Some(1.0));
        assert_eq!(dimension_type.has_ceiling, Some(false));

        let preset = pack.world_preset("normal").expect("normal world preset");
        assert!(preset.dimensions.contains_key("minecraft:overworld"));

        let list = pack
            .multi_noise_parameter_list("overworld")
            .expect("overworld parameter list");
        assert_eq!(list.biomes.len(), 1);
        assert_eq!(list.biomes[0].biome, "minecraft:plains");
        let report = pack
            .biome_parameter_report("minecraft:overworld")
            .expect("resolved parameter report");
        assert_eq!(report["biomes"][0]["biome"], "minecraft:plains");
        assert_eq!(report["biomes"][0]["parameters"]["offset"], 0.0);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn malformed_and_over_nested_worldgen_json_is_skipped() {
        let dir =
            std::env::temp_dir().join(format!("rad-datapack-malformed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let jar = dir.join("server-26.3.jar");

        let mut zip = Vec::new();
        // Invalid JSON.
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/structure_set/broken.json",
            b"{not json",
        );
        // Valid JSON of the wrong shape.
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/structure_set/mistyped.json",
            br#"{"structures": 5, "placement": "nope"}"#,
        );
        // Valid JSON nested far beyond the depth cap.
        let nested = format!("{}{}{}", "[".repeat(200), "0", "]".repeat(200));
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/multi_noise_biome_source_parameter_list/deep.json",
            nested.as_bytes(),
        );
        // A valid neighbour proves the loader keeps going after a skip.
        write_stored_zip_entry(
            &mut zip,
            "data/minecraft/worldgen/structure_set/ok.json",
            br#"{"structures": [], "placement": {"type": "minecraft:random_spread",
                                                  "spacing": 1, "separation": 0, "salt": 7}}"#,
        );
        std::fs::write(&jar, &zip).unwrap();

        let pack = VanillaDatapack::load_from_jar_or_fallback(Some(&jar));
        assert!(!pack.structure_sets.contains_key("minecraft:broken"));
        assert!(!pack.structure_sets.contains_key("minecraft:mistyped"));
        assert!(
            !pack
                .multi_noise_parameter_lists
                .contains_key("minecraft:deep")
        );
        assert_eq!(
            pack.structure_set("ok").expect("valid set").placement.salt,
            7
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
