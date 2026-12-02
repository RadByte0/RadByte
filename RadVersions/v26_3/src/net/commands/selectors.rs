use std::collections::HashMap;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectorBase {
    NearestPlayer,
    AllPlayers,
    AllEntities,
    RandomPlayer,
    SelfEntity,
    ExplicitName,
    ExplicitUuid,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectorSort {
    Nearest,
    Furthest,
    Random,
    Arbitrary,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DistanceRange {
    pub min: Option<f64>,
    pub max: Option<f64>,
}

impl DistanceRange {
    pub fn parse(raw: &str) -> Result<Self, String> {
        if let Some((a, b)) = raw.split_once("..") {
            let min = if a.is_empty() {
                None
            } else {
                Some(
                    a.parse::<f64>()
                        .map_err(|_| format!("invalid distance min: {a}"))?,
                )
            };
            let max = if b.is_empty() {
                None
            } else {
                Some(
                    b.parse::<f64>()
                        .map_err(|_| format!("invalid distance max: {b}"))?,
                )
            };
            Ok(Self { min, max })
        } else {
            let exact = raw
                .parse::<f64>()
                .map_err(|_| format!("invalid distance: {raw}"))?;
            Ok(Self {
                min: Some(exact),
                max: Some(exact),
            })
        }
    }

    pub fn matches(&self, dist: f64) -> bool {
        if let Some(min) = self.min
            && dist < min
        {
            return false;
        }
        if let Some(max) = self.max
            && dist > max
        {
            return false;
        }
        true
    }
}

#[derive(Debug, Clone)]
pub struct SelectorCandidate {
    pub id: String,
    pub name: String,
    pub entity_type: String,
    pub is_player: bool,
    pub pos: (f64, f64, f64),
    pub gamemode: Option<String>,
    pub tags: Vec<String>,
    pub team: Option<String>,
    pub level: i32,
    pub scores: HashMap<String, i32>,
}

#[derive(Debug, Clone)]
pub struct TargetSelector {
    pub base: SelectorBase,
    pub explicit_target: Option<String>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub z: Option<f64>,
    pub dx: Option<f64>,
    pub dy: Option<f64>,
    pub dz: Option<f64>,
    pub distance: Option<DistanceRange>,
    pub limit: Option<usize>,
    pub sort: SelectorSort,
    pub gamemode: Vec<(bool, String)>,
    pub entity_type: Vec<(bool, String)>,
    pub tag: Vec<(bool, String)>,
    pub team: Option<(bool, String)>,
    pub name: Option<(bool, String)>,
    pub level: Option<DistanceRange>,
    pub scores: HashMap<String, DistanceRange>,
}

impl TargetSelector {
    pub fn parse(input: &str) -> Result<Self, String> {
        let trimmed = input.trim();
        let (head, args_str) = if let Some(idx) = trimmed.find('[') {
            if !trimmed.ends_with(']') {
                return Err("unclosed selector arguments".to_string());
            }
            (&trimmed[..idx], Some(&trimmed[idx + 1..trimmed.len() - 1]))
        } else {
            (trimmed, None)
        };

        let (base, explicit_target, default_sort, default_limit) = match head {
            "@p" => (
                SelectorBase::NearestPlayer,
                None,
                SelectorSort::Nearest,
                Some(1),
            ),
            "@a" => (
                SelectorBase::AllPlayers,
                None,
                SelectorSort::Arbitrary,
                None,
            ),
            "@e" => (
                SelectorBase::AllEntities,
                None,
                SelectorSort::Arbitrary,
                None,
            ),
            "@r" => (
                SelectorBase::RandomPlayer,
                None,
                SelectorSort::Random,
                Some(1),
            ),
            "@s" => (
                SelectorBase::SelfEntity,
                None,
                SelectorSort::Arbitrary,
                Some(1),
            ),
            other if other.contains('-') && other.len() >= 32 => (
                SelectorBase::ExplicitUuid,
                Some(other.to_string()),
                SelectorSort::Arbitrary,
                Some(1),
            ),
            other if !other.is_empty() && !other.starts_with('@') => (
                SelectorBase::ExplicitName,
                Some(other.to_string()),
                SelectorSort::Arbitrary,
                Some(1),
            ),
            _ => return Err(format!("unknown selector: {head}")),
        };

        let mut sel = Self {
            base,
            explicit_target,
            x: None,
            y: None,
            z: None,
            dx: None,
            dy: None,
            dz: None,
            distance: None,
            limit: default_limit,
            sort: default_sort,
            gamemode: Vec::new(),
            entity_type: Vec::new(),
            tag: Vec::new(),
            team: None,
            name: None,
            level: None,
            scores: HashMap::new(),
        };

        if let Some(args) = args_str {
            for part in split_top_level(args, ',') {
                let part = part.trim();
                if part.is_empty() {
                    continue;
                }
                let (k, v) = part
                    .split_once('=')
                    .ok_or_else(|| format!("invalid selector arg: {part}"))?;
                let k = k.trim();
                let v = v.trim();
                match k {
                    "x" => sel.x = Some(v.parse().map_err(|_| format!("invalid x: {v}"))?),
                    "y" => sel.y = Some(v.parse().map_err(|_| format!("invalid y: {v}"))?),
                    "z" => sel.z = Some(v.parse().map_err(|_| format!("invalid z: {v}"))?),
                    "dx" => sel.dx = Some(v.parse().map_err(|_| format!("invalid dx: {v}"))?),
                    "dy" => sel.dy = Some(v.parse().map_err(|_| format!("invalid dy: {v}"))?),
                    "dz" => sel.dz = Some(v.parse().map_err(|_| format!("invalid dz: {v}"))?),
                    "distance" => sel.distance = Some(DistanceRange::parse(v)?),
                    "limit" => {
                        sel.limit = Some(v.parse().map_err(|_| format!("invalid limit: {v}"))?)
                    }
                    "sort" => {
                        sel.sort = match v {
                            "nearest" => SelectorSort::Nearest,
                            "furthest" => SelectorSort::Furthest,
                            "random" => SelectorSort::Random,
                            "arbitrary" => SelectorSort::Arbitrary,
                            _ => return Err(format!("invalid sort: {v}")),
                        };
                    }
                    "gamemode" => sel.gamemode.push(parse_negated(v)),
                    "type" => sel.entity_type.push(parse_negated(v)),
                    "tag" => sel.tag.push(parse_negated(v)),
                    "team" => sel.team = Some(parse_negated(v)),
                    "name" => sel.name = Some(parse_negated(v)),
                    "level" => sel.level = Some(DistanceRange::parse(v)?),
                    "scores" => {
                        let inner = v
                            .strip_prefix('{')
                            .and_then(|s| s.strip_suffix('}'))
                            .ok_or_else(|| format!("invalid scores: {v}"))?;
                        for score_part in inner.split(',') {
                            let score_part = score_part.trim();
                            if score_part.is_empty() {
                                continue;
                            }
                            let (obj, range_str) = score_part
                                .split_once('=')
                                .ok_or_else(|| format!("invalid score entry: {score_part}"))?;
                            sel.scores.insert(
                                obj.trim().to_string(),
                                DistanceRange::parse(range_str.trim())?,
                            );
                        }
                    }
                    _ => return Err(format!("unsupported selector arg: {k}")),
                }
            }
        }

        Ok(sel)
    }

    pub fn resolve<'a>(
        &self,
        origin: (f64, f64, f64),
        sender_id: Option<&str>,
        candidates: &'a [SelectorCandidate],
    ) -> Vec<&'a SelectorCandidate> {
        let ref_pos = (
            self.x.unwrap_or(origin.0),
            self.y.unwrap_or(origin.1),
            self.z.unwrap_or(origin.2),
        );

        let mut matched: Vec<&'a SelectorCandidate> = candidates
            .iter()
            .filter(|c| self.matches_candidate(c, ref_pos, sender_id))
            .collect();

        match self.sort {
            SelectorSort::Nearest => matched.sort_by(|a, b| {
                dist_sq(a.pos, ref_pos)
                    .partial_cmp(&dist_sq(b.pos, ref_pos))
                    .unwrap_or(std::cmp::Ordering::Equal)
            }),
            SelectorSort::Furthest => matched.sort_by(|a, b| {
                dist_sq(b.pos, ref_pos)
                    .partial_cmp(&dist_sq(a.pos, ref_pos))
                    .unwrap_or(std::cmp::Ordering::Equal)
            }),
            SelectorSort::Random => {
                matched.reverse();
            }
            SelectorSort::Arbitrary => {}
        }

        if let Some(limit) = self.limit {
            matched.truncate(limit);
        }
        matched
    }

    fn matches_candidate(
        &self,
        c: &SelectorCandidate,
        ref_pos: (f64, f64, f64),
        sender_id: Option<&str>,
    ) -> bool {
        match self.base {
            SelectorBase::NearestPlayer | SelectorBase::AllPlayers | SelectorBase::RandomPlayer => {
                if !c.is_player {
                    return false;
                }
            }
            SelectorBase::AllEntities => {}
            SelectorBase::SelfEntity => {
                if sender_id != Some(c.id.as_str()) {
                    return false;
                }
            }
            SelectorBase::ExplicitName => {
                if self.explicit_target.as_deref() != Some(c.name.as_str()) {
                    return false;
                }
            }
            SelectorBase::ExplicitUuid => {
                if self.explicit_target.as_deref() != Some(c.id.as_str()) {
                    return false;
                }
            }
        }

        if let Some(range) = self.distance
            && !range.matches(dist_sq(c.pos, ref_pos).sqrt())
        {
            return false;
        }
        if let Some(dx) = self.dx
            && (c.pos.0 < ref_pos.0 || c.pos.0 > ref_pos.0 + dx)
        {
            return false;
        }
        if let Some(dy) = self.dy
            && (c.pos.1 < ref_pos.1 || c.pos.1 > ref_pos.1 + dy)
        {
            return false;
        }
        if let Some(dz) = self.dz
            && (c.pos.2 < ref_pos.2 || c.pos.2 > ref_pos.2 + dz)
        {
            return false;
        }
        for (negated, gm) in &self.gamemode {
            let eq = c.gamemode.as_deref() == Some(gm.as_str());
            if (*negated && eq) || (!*negated && !eq) {
                return false;
            }
        }
        for (negated, ty) in &self.entity_type {
            let eq = c.entity_type == *ty;
            if (*negated && eq) || (!*negated && !eq) {
                return false;
            }
        }
        for (negated, tag) in &self.tag {
            let has = c.tags.iter().any(|t| t == tag);
            if (*negated && has) || (!*negated && !has) {
                return false;
            }
        }
        if let Some((negated, team)) = &self.team {
            let eq = c.team.as_deref() == Some(team.as_str());
            if (*negated && eq) || (!*negated && !eq) {
                return false;
            }
        }
        if let Some((negated, name)) = &self.name {
            let eq = c.name == *name;
            if (*negated && eq) || (!*negated && !eq) {
                return false;
            }
        }
        if let Some(level) = self.level
            && !level.matches(c.level as f64)
        {
            return false;
        }
        for (obj, range) in &self.scores {
            let val = c.scores.get(obj).copied().unwrap_or(0) as f64;
            if !range.matches(val) {
                return false;
            }
        }
        true
    }
}

fn parse_negated(v: &str) -> (bool, String) {
    if let Some(rest) = v.strip_prefix('!') {
        (true, rest.to_string())
    } else {
        (false, v.to_string())
    }
}

fn split_top_level(s: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (i, ch) in s.char_indices() {
        match ch {
            '{' | '[' => depth += 1,
            '}' | ']' => depth = depth.saturating_sub(1),
            c if c == sep && depth == 0 => {
                out.push(&s[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&s[start..]);
    out
}

fn dist_sq(a: (f64, f64, f64), b: (f64, f64, f64)) -> f64 {
    let dx = a.0 - b.0;
    let dy = a.1 - b.1;
    let dz = a.2 - b.2;
    dx * dx + dy * dy + dz * dz
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn target_selector_parses_and_resolves_filters_distance_limit_and_sort() {
        let candidates = vec![
            SelectorCandidate {
                id: "1".to_string(),
                name: "Alice".to_string(),
                entity_type: "minecraft:player".to_string(),
                is_player: true,
                pos: (2.0, 64.0, 0.0),
                gamemode: Some("survival".to_string()),
                tags: vec!["vip".to_string()],
                team: Some("red".to_string()),
                level: 10,
                scores: HashMap::from([("kills".to_string(), 5)]),
            },
            SelectorCandidate {
                id: "2".to_string(),
                name: "Bob".to_string(),
                entity_type: "minecraft:player".to_string(),
                is_player: true,
                pos: (8.0, 64.0, 0.0),
                gamemode: Some("creative".to_string()),
                tags: vec![],
                team: None,
                level: 1,
                scores: HashMap::new(),
            },
        ];

        let sel = TargetSelector::parse(
            "@a[distance=..10,gamemode=!creative,tag=vip,scores={kills=3..},sort=nearest,limit=1]",
        )
        .expect("parse selector");
        let resolved = sel.resolve((0.0, 64.0, 0.0), Some("1"), &candidates);
        assert_eq!(resolved.len(), 1);
        assert_eq!(resolved[0].name, "Alice");
    }
}
