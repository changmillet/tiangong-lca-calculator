//! Conservative annual-volume eligibility after a caller has selected a provider tier.
//!
//! This module does not discover a reference unit or certify production evidence.
//! The caller must supply the verified quantitative-reference unit. Only an explicit
//! registry of equal-scale names and exact physical scale factors is accepted.

use std::collections::BTreeSet;

use anyhow::{Result, ensure};
use serde::Serialize;
use serde_json::{Map, Value};

const MAX_EXPRESSION_BYTES: usize = 4096;
const WEIGHT_SUM_TOLERANCE: f64 = 1.0e-12;

/// Machine-readable eligibility; never contains an authored statement.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum EligibilityReason {
    Eligible,
    Missing,
    MissingMarker,
    InvalidStructure,
    InvalidFormat,
    MissingAnnualPeriod,
    NonPositiveAmount,
    AmountOutOfRange,
    UnsupportedReferenceUnit,
    UnsupportedUnit,
    IncompatibleUnit,
    QuantityConflict,
    UnitConflict,
    InvalidLanguage,
}

/// An eligible annual quantity in the caller's verified reference-unit basis.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Eligibility {
    pub reason: EligibilityReason,
    pub normalized: Option<f64>,
}

impl Eligibility {
    fn rejected(reason: EligibilityReason) -> Self {
        Self {
            reason,
            normalized: None,
        }
    }

    /// Returns whether the reason and the finite positive quantity agree.
    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.reason == EligibilityReason::Eligible
            && self
                .normalized
                .is_some_and(|quantity| quantity.is_finite() && quantity > 0.0)
    }
}

/// Why this already-selected tier received its shares.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitReason {
    SingleProvider { eligibility: EligibilityReason },
    CompleteAnnualVolume,
    IncompleteAnnualVolume { causes: Vec<EligibilityReason> },
    UnrepresentableShares,
}

/// All providers remain present, including when the entire tier falls back.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct VolumeSplit {
    pub weights: Vec<(i32, f64)>,
    pub reason: SplitReason,
    pub equal_fallback: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Dimension {
    Mass,
    Length,
    Area,
    Volume,
    Energy,
    VehicleDistance,
    PassengerDistance,
    FreightDistance,
}

#[derive(Clone, Copy, Debug)]
struct Unit {
    dimension: Dimension,
    identity: &'static str,
    scale: f64,
}

// Factors are exact definitions of the named units, not inferred source conditions.
// In particular Nm3, arbitrary activity units, unit/p and Item(s) are not approved.
fn unit(text: &str) -> Option<Unit> {
    let (dimension, identity, scale) = match text.trim() {
        "kg" | "kilogram" | "kilograms" | "千克" | "公斤" => (Dimension::Mass, "kg", 1.0),
        "t" | "tonne" | "tonnes" | "metric tonne" | "metric tonnes" | "吨" | "公吨" => {
            (Dimension::Mass, "t", 1000.0)
        }
        "g" => (Dimension::Mass, "g", 1.0e-3),
        "mg" => (Dimension::Mass, "mg", 1.0e-6),
        "m" => (Dimension::Length, "m", 1.0),
        "km" => (Dimension::Length, "km", 1000.0),
        "cm" => (Dimension::Length, "cm", 1.0e-2),
        "mm" => (Dimension::Length, "mm", 1.0e-3),
        "m2" | "m²" => (Dimension::Area, "m2", 1.0),
        "km2" | "km²" => (Dimension::Area, "km2", 1.0e6),
        "m3" | "m³" | "立方米" => (Dimension::Volume, "m3", 1.0),
        "l" | "L" => (Dimension::Volume, "L", 1.0e-3),
        "J" => (Dimension::Energy, "J", 1.0),
        "kJ" => (Dimension::Energy, "kJ", 1000.0),
        "MJ" => (Dimension::Energy, "MJ", 1.0e6),
        "GJ" => (Dimension::Energy, "GJ", 1.0e9),
        "Wh" => (Dimension::Energy, "Wh", 3600.0),
        "kWh" | "千瓦时" => (Dimension::Energy, "kWh", 3.6e6),
        "MWh" | "兆瓦时" => (Dimension::Energy, "MWh", 3.6e9),
        "GWh" | "吉瓦时" => (Dimension::Energy, "GWh", 3.6e12),
        "TWh" | "太瓦时" => (Dimension::Energy, "TWh", 3.6e15),
        "vkm" => (Dimension::VehicleDistance, "vkm", 1.0),
        "Mio.vkm" | "百万车辆公里" => (Dimension::VehicleDistance, "Mio.vkm", 1.0e6),
        "pkm" => (Dimension::PassengerDistance, "pkm", 1.0),
        "tkm" => (Dimension::FreightDistance, "tkm", 1.0),
        _ => return None,
    };
    Some(Unit {
        dimension,
        identity,
        scale,
    })
}

struct Amount {
    value: f64,
    identity: String,
}

struct Reading {
    amount: Amount,
    unit: Unit,
}

type Checked<T> = std::result::Result<T, EligibilityReason>;

// A bounded ASCII decimal grammar, including scientific notation, with no comma,
// NaN, infinity, locale grouping or trailing prose. Identity is decimal, not f64.
fn amount(text: &str) -> Checked<Amount> {
    if text.is_empty() || text.len() > MAX_EXPRESSION_BYTES {
        return Err(EligibilityReason::InvalidFormat);
    }
    let bytes = text.as_bytes();
    let mut cursor = usize::from(matches!(bytes[0], b'+' | b'-'));
    let start = cursor;
    while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
        cursor += 1;
    }
    let integer_digits = cursor - start;
    let mut fraction_digits = 0;
    if bytes.get(cursor) == Some(&b'.') {
        cursor += 1;
        let fraction_start = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
            cursor += 1;
        }
        fraction_digits = cursor - fraction_start;
    }
    if integer_digits + fraction_digits == 0 {
        return Err(EligibilityReason::InvalidFormat);
    }
    let mantissa_end = cursor;
    let mut exponent = 0_i32;
    if matches!(bytes.get(cursor), Some(b'e' | b'E')) {
        cursor += 1;
        let exponent_start = cursor;
        if matches!(bytes.get(cursor), Some(b'+' | b'-')) {
            cursor += 1;
        }
        let exponent_digits = cursor;
        while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
            cursor += 1;
        }
        if cursor == exponent_digits {
            return Err(EligibilityReason::InvalidFormat);
        }
        exponent = text[exponent_start..cursor]
            .parse()
            .map_err(|_| EligibilityReason::AmountOutOfRange)?;
    }
    if cursor != bytes.len() {
        return Err(EligibilityReason::InvalidFormat);
    }
    let digits: String = text[..mantissa_end]
        .chars()
        .filter(char::is_ascii_digit)
        .collect();
    let significant = digits.trim_start_matches('0');
    if bytes[0] == b'-' || significant.is_empty() {
        return Err(EligibilityReason::NonPositiveAmount);
    }
    let value = text
        .parse::<f64>()
        .map_err(|_| EligibilityReason::AmountOutOfRange)?;
    if !value.is_finite() || value <= 0.0 {
        return Err(EligibilityReason::AmountOutOfRange);
    }
    let reduced = significant.trim_end_matches('0');
    let fraction =
        i32::try_from(fraction_digits).map_err(|_| EligibilityReason::AmountOutOfRange)?;
    let trailing = i32::try_from(significant.len() - reduced.len())
        .map_err(|_| EligibilityReason::AmountOutOfRange)?;
    let power = exponent
        .checked_sub(fraction)
        .and_then(|power| power.checked_add(trailing))
        .ok_or(EligibilityReason::AmountOutOfRange)?;
    Ok(Amount {
        value,
        identity: format!("{reduced}e{power}"),
    })
}

fn annual_period(period: &str) -> bool {
    matches!(
        period.trim().to_ascii_lowercase().as_str(),
        "year" | "yr" | "a" | "年"
    )
}

fn strip_period(text: &str) -> Option<&str> {
    if let Some((unit, period)) = text.rsplit_once('/') {
        return annual_period(period).then(|| unit.trim());
    }
    let text = text.trim_end();
    let mut tail = text.split_whitespace().rev();
    let period = tail.next()?;
    let per = tail.next()?;
    if !(period.eq_ignore_ascii_case("year") || period.eq_ignore_ascii_case("annum"))
        || !per.eq_ignore_ascii_case("per")
    {
        return None;
    }
    let prefix = text[..text.len() - period.len()].trim_end();
    Some(prefix[..prefix.len() - per.len()].trim_end())
}

fn period_hint(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "/year",
        "/yr",
        "/a",
        "/年",
        "per year",
        "per annum",
        "每年",
        "年度",
    ]
    .iter()
    .any(|hint| lower.contains(hint))
}

fn parentheses(text: &str) -> Checked<(&str, Option<&str>)> {
    let Some((start, opening)) = text.char_indices().find(|(_, c)| matches!(c, '(' | '（')) else {
        return if text.contains([')', '）']) {
            Err(EligibilityReason::InvalidFormat)
        } else {
            Ok((text, None))
        };
    };
    let closing = if opening == '(' { ')' } else { '）' };
    let Some(without_end) = text.strip_suffix(closing) else {
        return Err(EligibilityReason::InvalidFormat);
    };
    let inside = &without_end[start + opening.len_utf8()..];
    let primary = text[..start].trim();
    if primary.is_empty()
        || inside.trim().is_empty()
        || primary.contains(['(', ')', '（', '）'])
        || inside.contains(['(', ')', '（', '）'])
    {
        return Err(EligibilityReason::InvalidFormat);
    }
    Ok((primary, Some(inside.trim())))
}

fn missing_marker(text: &str) -> bool {
    text.contains("missing-data-sentinel") || text.contains("缺失数据占位值")
}

fn text_reading(text: &str) -> Checked<Reading> {
    if text.len() > MAX_EXPRESSION_BYTES {
        return Err(EligibilityReason::InvalidFormat);
    }
    let text = text.trim();
    if missing_marker(text) {
        return Err(EligibilityReason::MissingMarker);
    }
    let split = text
        .find(char::is_whitespace)
        .ok_or(EligibilityReason::InvalidFormat)?;
    let amount = amount(&text[..split])?;
    let (primary, annotation) = parentheses(text[split..].trim())?;
    let named = strip_period(primary).ok_or_else(|| {
        if period_hint(primary) {
            EligibilityReason::InvalidFormat
        } else {
            EligibilityReason::MissingAnnualPeriod
        }
    })?;
    let unit = unit(named).ok_or(EligibilityReason::UnsupportedUnit)?;
    if let Some(annotation) = annotation {
        let label = strip_period(annotation).unwrap_or(annotation);
        let other = unit_or_annotation(label)?;
        if other.identity != unit.identity {
            return Err(EligibilityReason::UnitConflict);
        }
    }
    Ok(Reading { amount, unit })
}

fn unit_or_annotation(text: &str) -> Checked<Unit> {
    unit(text).ok_or(EligibilityReason::InvalidFormat)
}

fn structured(map: &Map<String, Value>) -> Checked<Reading> {
    if map.len() != 3
        || !["amount", "unit", "period"]
            .iter()
            .all(|key| map.contains_key(*key))
    {
        return Err(EligibilityReason::InvalidStructure);
    }
    let period = map["period"]
        .as_str()
        .ok_or(EligibilityReason::InvalidStructure)?;
    if !annual_period(period) {
        return Err(EligibilityReason::MissingAnnualPeriod);
    }
    let named = map["unit"]
        .as_str()
        .ok_or(EligibilityReason::InvalidStructure)?;
    if missing_marker(named) {
        return Err(EligibilityReason::MissingMarker);
    }
    let unit = unit(named).ok_or(EligibilityReason::UnsupportedUnit)?;
    let amount = match &map["amount"] {
        Value::String(text) => amount(text.trim())?,
        Value::Number(number) => amount(&number.to_string())?,
        _ => return Err(EligibilityReason::InvalidStructure),
    };
    Ok(Reading { amount, unit })
}

fn localized<'a>(value: &'a Value, languages: &mut BTreeSet<String>) -> Checked<&'a str> {
    let map = value
        .as_object()
        .ok_or(EligibilityReason::InvalidStructure)?;
    if map.len() != 2 {
        return Err(EligibilityReason::InvalidStructure);
    }
    let language = map
        .get("@xml:lang")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|language| !language.is_empty())
        .ok_or(EligibilityReason::InvalidLanguage)?;
    if !languages.insert(language.to_ascii_lowercase()) {
        return Err(EligibilityReason::InvalidLanguage);
    }
    map.get("#text")
        .and_then(Value::as_str)
        .ok_or(EligibilityReason::InvalidStructure)
}

fn readings(value: &Value) -> Checked<Vec<Reading>> {
    match value {
        Value::Null => Err(EligibilityReason::Missing),
        Value::String(text) => Ok(vec![text_reading(text)?]),
        Value::Object(map)
            if ["amount", "unit", "period"]
                .iter()
                .any(|key| map.contains_key(*key)) =>
        {
            Ok(vec![structured(map)?])
        }
        Value::Object(_) => {
            let text = localized(value, &mut BTreeSet::new())?;
            Ok(vec![text_reading(text)?])
        }
        Value::Array(items) => {
            if items.is_empty() {
                return Err(EligibilityReason::Missing);
            }
            let mut languages = BTreeSet::new();
            let texts = items
                .iter()
                .map(|value| localized(value, &mut languages))
                .collect::<Checked<Vec<_>>>()?;
            if texts.iter().any(|text| missing_marker(text)) {
                return Err(EligibilityReason::MissingMarker);
            }
            texts.into_iter().map(text_reading).collect()
        }
        _ => Err(EligibilityReason::InvalidStructure),
    }
}

/// Assesses the annual field without modifying it or trusting an unrecognized unit.
///
/// Structured input is exactly `{amount, unit, period}`. Legacy text must be a
/// complete quantity/unit/annual-period expression; TIDAS multilingual objects
/// must have distinct nonempty language tags. Translations must retain the same
/// decimal quantity and equal-scale unit identity before conversion to the basis.
#[must_use]
pub fn assess(volume: Option<&Value>, reference_unit: &str) -> Eligibility {
    let Some(volume) = volume else {
        return Eligibility::rejected(EligibilityReason::Missing);
    };
    let readings = match readings(volume) {
        Ok(readings) => readings,
        Err(reason) => return Eligibility::rejected(reason),
    };
    let Some(reference) = unit(reference_unit) else {
        return Eligibility::rejected(EligibilityReason::UnsupportedReferenceUnit);
    };
    let first = &readings[0];
    if readings
        .iter()
        .any(|reading| reading.amount.identity != first.amount.identity)
    {
        return Eligibility::rejected(EligibilityReason::QuantityConflict);
    }
    if readings
        .iter()
        .any(|reading| reading.unit.identity != first.unit.identity)
    {
        return Eligibility::rejected(EligibilityReason::UnitConflict);
    }
    if first.unit.dimension != reference.dimension {
        return Eligibility::rejected(EligibilityReason::IncompatibleUnit);
    }
    // Divide the bounded unit scales first: the physical quantity may be near
    // f64::MAX even when its result in the reference basis is representable.
    let normalized = first.amount.value * (first.unit.scale / reference.scale);
    if !normalized.is_finite() || normalized <= 0.0 {
        return Eligibility::rejected(EligibilityReason::AmountOutOfRange);
    }
    Eligibility {
        reason: EligibilityReason::Eligible,
        normalized: Some(normalized),
    }
}

fn compensated_sum(values: impl Iterator<Item = f64>) -> f64 {
    let (mut sum, mut correction) = (0.0, 0.0);
    for value in values {
        let adjusted = value - correction;
        let next = sum + adjusted;
        correction = (next - sum) - adjusted;
        sum = next;
    }
    sum
}

fn equal_split(tier: &[(i32, Eligibility)], count: f64, reason: SplitReason) -> VolumeSplit {
    VolumeSplit {
        weights: tier.iter().map(|(id, _)| (*id, 1.0 / count)).collect(),
        reason,
        equal_fallback: true,
    }
}

/// Splits only an already-selected tier, keeping every provider in its input order.
///
/// Missing/incompatible evidence falls back for the whole tier. Extreme ranges
/// that would turn a positive share into zero also fall back explicitly. Empty
/// tiers and repeated provider indices are caller errors rather than a valid mix.
pub fn split(tier: &[(i32, Eligibility)]) -> Result<VolumeSplit> {
    ensure!(!tier.is_empty(), "annual-volume tier must not be empty");
    let count = u32::try_from(tier.len()).map(f64::from)?;
    let mut ids = BTreeSet::new();
    ensure!(
        tier.iter().all(|(id, _)| ids.insert(*id)),
        "annual-volume tier has repeated provider indices"
    );
    if let [(id, eligibility)] = tier {
        return Ok(VolumeSplit {
            weights: vec![(*id, 1.0)],
            reason: SplitReason::SingleProvider {
                eligibility: eligibility.reason,
            },
            equal_fallback: false,
        });
    }
    let causes = tier
        .iter()
        .filter_map(|(_, eligibility)| {
            if eligibility.is_valid() {
                None
            } else if eligibility.reason == EligibilityReason::Eligible {
                Some(EligibilityReason::AmountOutOfRange)
            } else {
                Some(eligibility.reason)
            }
        })
        .collect::<BTreeSet<_>>();
    if !causes.is_empty() {
        return Ok(equal_split(
            tier,
            count,
            SplitReason::IncompleteAnnualVolume {
                causes: causes.into_iter().collect(),
            },
        ));
    }
    let maximum = tier
        .iter()
        .filter_map(|(_, value)| value.normalized)
        .fold(0.0, f64::max);
    let scaled: Vec<_> = tier
        .iter()
        .map(|(id, value)| (*id, value.normalized.unwrap_or_default() / maximum))
        .collect();
    let total = compensated_sum(scaled.iter().map(|(_, value)| *value));
    let weights: Vec<_> = scaled
        .iter()
        .map(|(id, value)| (*id, *value / total))
        .collect();
    if !total.is_finite()
        || total <= 0.0
        || weights
            .iter()
            .any(|(_, value)| !value.is_finite() || *value <= 0.0)
        || (compensated_sum(weights.iter().map(|(_, value)| *value)) - 1.0).abs()
            > WEIGHT_SUM_TOLERANCE
    {
        return Ok(equal_split(tier, count, SplitReason::UnrepresentableShares));
    }
    Ok(VolumeSplit {
        weights,
        reason: SplitReason::CompleteAnnualVolume,
        equal_fallback: false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn text(value: &str, reference: &str) -> Eligibility {
        assess(Some(&json!(value)), reference)
    }

    fn valid(value: f64) -> Eligibility {
        Eligibility {
            reason: EligibilityReason::Eligible,
            normalized: Some(value),
        }
    }

    fn close(a: f64, b: f64) {
        assert!((a - b).abs() <= a.abs().max(b.abs()).max(1.0) * 1.0e-12);
    }

    fn reject(value: &Value, reference: &str, reason: EligibilityReason) {
        let actual = assess(Some(value), reference);
        assert_eq!(actual.reason, reason);
        assert_eq!(actual.normalized, None);
        assert!(!actual.is_valid());
    }

    #[test]
    fn exact_mass_and_period_forms() {
        for value in [
            "1 t/year",
            "1 tonne/yr",
            "1 metric tonne/a",
            "1 公吨/年",
            "1 t per year",
            "1 t per annum",
            "1 t / YEAR",
        ] {
            close(text(value, "kg").normalized.unwrap(), 1000.0);
        }
        close(text("500 kg/year", "t").normalized.unwrap(), 0.5);
        close(text("1e308 kg/year", "t").normalized.unwrap(), 1.0e305);
    }

    #[test]
    fn explicit_physical_registry_and_scales() {
        for (source, reference, expected) in [
            ("1 kWh/year", "MJ", 3.6),
            ("1 GWh/year", "MJ", 3.6e6),
            ("1 m³/year", "L", 1000.0),
            ("1 km/year", "m", 1000.0),
            ("1 km²/year", "m²", 1.0e6),
            ("1 Mio.vkm/a", "vkm", 1.0e6),
            ("1 百万车辆公里/年", "Mio.vkm", 1.0),
            ("1 pkm/year", "pkm", 1.0),
            ("1 tkm/year", "tkm", 1.0),
        ] {
            close(text(source, reference).normalized.unwrap(), expected);
        }
    }

    #[test]
    fn structured_annual_is_strict_and_normalized() {
        for amount in [json!(1), json!("1e0")] {
            let result = assess(
                Some(&json!({"amount":amount,"unit":"t","period":"year"})),
                "kg",
            );
            assert!(result.is_valid());
            close(result.normalized.unwrap(), 1000.0);
        }
        for value in [
            json!({"amount":1,"unit":"t"}),
            json!({"amount":1,"unit":"t","period":"year","note":"normalization"}),
            json!({"amount":true,"unit":"t","period":"year"}),
            json!({"amount":1,"unit":"t","period":1}),
        ] {
            reject(&value, "kg", EligibilityReason::InvalidStructure);
        }
        reject(
            &json!({"amount":1,"unit":"t","period":"month"}),
            "kg",
            EligibilityReason::MissingAnnualPeriod,
        );
        reject(
            &json!({"amount":1,"unit":"t/year","period":"year"}),
            "kg",
            EligibilityReason::UnsupportedUnit,
        );
    }

    #[test]
    fn missing_values_and_literals_stay_distinct() {
        assert_eq!(assess(None, "kg").reason, EligibilityReason::Missing);
        for value in [Value::Null, json!([])] {
            reject(&value, "kg", EligibilityReason::Missing);
        }
        for value in [
            "9999 missing-data-sentinel/year",
            "9999 缺失数据占位值/年",
            "9999 missing-data-sentinel/year（说明）",
        ] {
            reject(&json!(value), "kg", EligibilityReason::MissingMarker);
        }
        assert!(text("9999 kg/year", "kg").is_valid());
        reject(
            &json!({"amount":9999,"unit":"missing-data-sentinel","period":"year"}),
            "kg",
            EligibilityReason::MissingMarker,
        );
    }

    #[test]
    fn no_numeric_prefix_or_normalization_prose() {
        for value in [
            "300",
            "year 2024, 5000t",
            "2024, 5000 t/year",
            "1kg/year",
            "1 kg/year; normalization-only",
            "1 kg/year based on one batch",
            "1 kg/year（normalization-only）",
            "1 kg/year（估计）",
            "1 kg/year（用途说明）",
        ] {
            let result = text(value, "kg");
            assert!(!result.is_valid(), "{value}");
            assert_eq!(result.normalized, None);
        }
        reject(&json!("1 kg"), "kg", EligibilityReason::MissingAnnualPeriod);
        reject(&json!(300), "kg", EligibilityReason::InvalidStructure);
    }

    #[test]
    fn strict_decimal_grammar_and_positive_range() {
        for value in ["0 kg/year", "-1 kg/year", "-0 kg/year"] {
            reject(&json!(value), "kg", EligibilityReason::NonPositiveAmount);
        }
        for value in [
            "NaN kg/year",
            "inf kg/year",
            "1,000 kg/year",
            "1_000 kg/year",
            "1e kg/year",
            "+ kg/year",
        ] {
            reject(&json!(value), "kg", EligibilityReason::InvalidFormat);
        }
        for value in ["1e309 kg/year", "1e-400 kg/year", "1e9999999999 kg/year"] {
            reject(&json!(value), "kg", EligibilityReason::AmountOutOfRange);
        }
        for value in ["+.5 kg/year", "1. kg/year", "1e+2 kg/year", ".001 kg/year"] {
            assert!(text(value, "kg").is_valid());
        }
    }

    #[test]
    fn unknown_reference_or_unit_never_qualifies_by_same_name() {
        for value in ["activity", "Nm3", "Item(s)", "unit", "p", "Bq"] {
            let annual = format!("1 {value}/year");
            assert!(!text(&annual, value).is_valid());
        }
        reject(
            &json!("1 kg/year"),
            "activity",
            EligibilityReason::UnsupportedReferenceUnit,
        );
        reject(
            &json!("1 activity/year"),
            "kg",
            EligibilityReason::UnsupportedUnit,
        );
        reject(
            &json!("1 Nm3/year"),
            "m3",
            EligibilityReason::UnsupportedUnit,
        );
        for value in ["1 ton/year", "1 tons/year", "1 KG/year"] {
            reject(&json!(value), "kg", EligibilityReason::UnsupportedUnit);
        }
    }

    #[test]
    fn unlike_dimensions_never_get_shared_weights() {
        for (value, reference) in [
            ("1 kg/year", "MJ"),
            ("1 vkm/year", "pkm"),
            ("1 pkm/year", "tkm"),
            ("1 m/year", "m2"),
        ] {
            reject(
                &json!(value),
                reference,
                EligibilityReason::IncompatibleUnit,
            );
        }
    }

    #[test]
    fn pure_unit_annotations_must_have_identical_scale() {
        for value in [
            "1 t/year（吨/年）",
            "1 t/year(tonne)",
            "1 kg/year（千克）",
            "1 m³/year（立方米/年）",
            "1 GWh/year（吉瓦时）",
        ] {
            assert!(
                text(
                    value,
                    if value.contains("GWh") {
                        "MJ"
                    } else if value.contains("m³") {
                        "m3"
                    } else {
                        "kg"
                    }
                )
                .is_valid()
            );
        }
        reject(
            &json!("1 t/year（kg/年）"),
            "kg",
            EligibilityReason::UnitConflict,
        );
        reject(
            &json!("1 Mio.vkm/year（vkm）"),
            "vkm",
            EligibilityReason::UnitConflict,
        );
        for value in [
            "1 kg/year（1 kg）",
            "1 kg/year（kg）（kg）",
            "1 kg/year(kg）",
            "1 kg/year((kg))",
            "1 kg/year（kg） tail",
        ] {
            assert!(!text(value, "kg").is_valid());
        }
    }

    #[test]
    fn multilingual_quantity_uses_exact_decimal_identity() {
        let result = assess(
            Some(
                &json!([{"@xml:lang":"en","#text":"1e3 t/year"},{"@xml:lang":"zh","#text":"1000 吨/年"}]),
            ),
            "kg",
        );
        close(result.normalized.unwrap(), 1.0e6);
        for (a, b) in [
            ("1 t/year", "1000 kg/年"),
            ("9007199254740992 kg/year", "9007199254740993 kg/年"),
        ] {
            reject(
                &json!([{"@xml:lang":"en","#text":a},{"@xml:lang":"zh","#text":b}]),
                "kg",
                EligibilityReason::QuantityConflict,
            );
        }
        reject(
            &json!([{"@xml:lang":"en","#text":"1 t/year"},{"@xml:lang":"zh","#text":"1 kg/年"}]),
            "kg",
            EligibilityReason::UnitConflict,
        );
    }

    #[test]
    fn multilingual_all_entries_are_mandatory_and_tags_unique() {
        assert!(assess(Some(&json!({"@xml:lang":"en","#text":"1 kg/year"})), "kg").is_valid());
        for value in [
            json!([{"@xml:lang":"en","#text":"1 kg/year"},{"@xml:lang":"EN","#text":"1 kg/year"}]),
            json!({"@xml:lang":" ","#text":"1 kg/year"}),
        ] {
            reject(&value, "kg", EligibilityReason::InvalidLanguage);
        }
        for value in [
            json!({"#text":"1 kg/year"}),
            json!(["1 kg/year"]),
            json!({"@xml:lang":"en","#text":"1 kg/year","note":"extra"}),
        ] {
            assert!(!assess(Some(&value), "kg").is_valid());
        }
        let values =
            json!([{"@xml:lang":"en","#text":"1 kg/year"},{"@xml:lang":"zh","#text":"unknown"}]);
        assert!(!assess(Some(&values), "kg").is_valid());
        reject(
            &json!([{"@xml:lang":"en","#text":"1 kg/year"},{"@xml:lang":"zh","#text":"9999 缺失数据占位值/年"}]),
            "kg",
            EligibilityReason::MissingMarker,
        );
    }

    #[test]
    fn normalization_never_overflows_or_underflows_silently() {
        reject(
            &json!("1e308 t/year"),
            "kg",
            EligibilityReason::AmountOutOfRange,
        );
        reject(
            &json!("5e-324 mg/year"),
            "t",
            EligibilityReason::AmountOutOfRange,
        );
        assert!(text("5e-324 kg/year", "kg").is_valid());
    }

    #[test]
    fn bounded_input_does_not_parse_a_prefix() {
        assert!(
            !text(
                &format!("1 kg/year{}", " ".repeat(MAX_EXPRESSION_BYTES)),
                "kg"
            )
            .is_valid()
        );
        assert!(
            !text(
                &format!("{} kg/year", "1".repeat(MAX_EXPRESSION_BYTES)),
                "kg"
            )
            .is_valid()
        );
    }

    #[test]
    fn complete_tier_mass_example_is_two_to_one() {
        let result = split(&[(7, text("1 t/year", "kg")), (2, text("500 kg/year", "kg"))]).unwrap();
        assert_eq!(result.reason, SplitReason::CompleteAnnualVolume);
        assert!(!result.equal_fallback);
        assert_eq!(
            result.weights.iter().map(|x| x.0).collect::<Vec<_>>(),
            vec![7, 2]
        );
        close(result.weights[0].1, 2.0 / 3.0);
        close(result.weights[1].1, 1.0 / 3.0);
    }

    #[test]
    fn incomplete_tier_never_blends_a_fallback_one_with_a_large_value() {
        for missing in [
            assess(None, "kg"),
            text("1000 kg/year; normalization-only", "kg"),
            text("1 MJ/year", "kg"),
        ] {
            let result = split(&[(3, valid(1.0e20)), (4, missing)]).unwrap();
            assert_eq!(result.weights, vec![(3, 0.5), (4, 0.5)]);
            assert!(result.equal_fallback);
            assert!(matches!(
                result.reason,
                SplitReason::IncompleteAnnualVolume { .. }
            ));
        }
    }

    #[test]
    fn fallback_keeps_all_reason_categories_without_authored_text() {
        let result = split(&[
            (1, Eligibility::rejected(EligibilityReason::Missing)),
            (2, Eligibility::rejected(EligibilityReason::UnitConflict)),
            (3, Eligibility::rejected(EligibilityReason::Missing)),
        ])
        .unwrap();
        assert_eq!(
            result.reason,
            SplitReason::IncompleteAnnualVolume {
                causes: vec![EligibilityReason::Missing, EligibilityReason::UnitConflict]
            }
        );
        close(result.weights.iter().map(|x| x.1).sum(), 1.0);
        let serialized = serde_json::to_string(&result).unwrap();
        assert!(!serialized.contains("#text"));
    }

    #[test]
    fn valid_large_values_do_not_overflow_the_denominator() {
        let result = split(&[(1, valid(f64::MAX)), (2, valid(f64::MAX))]).unwrap();
        assert_eq!(result.weights, vec![(1, 0.5), (2, 0.5)]);
        assert!(!result.equal_fallback);
        let result = split(&[(1, valid(f64::MAX)), (2, valid(f64::MAX / 2.0))]).unwrap();
        close(result.weights[0].1, 2.0 / 3.0);
    }

    #[test]
    fn unrepresentable_shares_fall_back_instead_of_losing_a_provider() {
        let result = split(&[(1, valid(f64::MAX)), (2, valid(f64::from_bits(1)))]).unwrap();
        assert_eq!(result.reason, SplitReason::UnrepresentableShares);
        assert!(result.equal_fallback);
        assert_eq!(result.weights, vec![(1, 0.5), (2, 0.5)]);
        let result =
            split(&[(1, valid(f64::from_bits(1))), (2, valid(f64::from_bits(1)))]).unwrap();
        assert_eq!(result.weights, vec![(1, 0.5), (2, 0.5)]);
        assert!(!result.equal_fallback);
    }

    #[test]
    fn inconsistent_public_eligibility_cannot_produce_weights() {
        for normalized in [
            None,
            Some(f64::NAN),
            Some(f64::INFINITY),
            Some(0.0),
            Some(-1.0),
        ] {
            let result = split(&[
                (1, valid(100.0)),
                (
                    2,
                    Eligibility {
                        reason: EligibilityReason::Eligible,
                        normalized,
                    },
                ),
            ])
            .unwrap();
            assert!(result.equal_fallback);
            assert_eq!(result.weights, vec![(1, 0.5), (2, 0.5)]);
        }
        let result = split(&[
            (1, valid(100.0)),
            (
                2,
                Eligibility {
                    reason: EligibilityReason::Missing,
                    normalized: Some(100.0),
                },
            ),
        ])
        .unwrap();
        assert!(result.equal_fallback);
    }

    #[test]
    fn single_provider_needs_no_observed_market_share() {
        let result = split(&[(9, assess(None, "kg"))]).unwrap();
        assert_eq!(result.weights, vec![(9, 1.0)]);
        assert!(!result.equal_fallback);
        assert_eq!(
            result.reason,
            SplitReason::SingleProvider {
                eligibility: EligibilityReason::Missing
            }
        );
        assert!(split(&[]).is_err());
        assert!(split(&[(1, valid(1.0)), (1, valid(2.0))]).is_err());
    }

    #[test]
    fn result_order_and_repeated_runs_are_deterministic() {
        let tier = [(9, valid(3.0)), (-4, valid(2.0)), (20, valid(1.0))];
        let a = split(&tier).unwrap();
        assert_eq!(a, split(&tier).unwrap());
        assert_eq!(
            a.weights.iter().map(|x| x.0).collect::<Vec<_>>(),
            vec![9, -4, 20]
        );
        close(a.weights.iter().map(|x| x.1).sum(), 1.0);
    }
}
