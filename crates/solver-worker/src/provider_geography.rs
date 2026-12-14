//! Supply-region primitives shared by snapshot compilation and offline diagnostics.
use crate::compiled_graph::CompiledProviderGeographyTier;

#[derive(Debug, Clone)]
struct LocationDescriptor {
    canonical: Option<String>,
    country_code: Option<String>,
    region_group: Option<&'static str>,
    is_subnational: bool,
    is_global: bool,
}

#[must_use]
pub fn geo_score(consumer_location: Option<&str>, provider_location: Option<&str>) -> f64 {
    let consumer = parse_location_descriptor(consumer_location);
    let provider = parse_location_descriptor(provider_location);
    if consumer.is_subnational
        && provider.is_subnational
        && consumer.canonical.is_some()
        && consumer.canonical == provider.canonical
    {
        return 1.0;
    }
    if consumer.country_code.is_some() && consumer.country_code == provider.country_code {
        return 0.85;
    }
    if consumer.region_group.is_some() && consumer.region_group == provider.region_group {
        return 0.6;
    }
    if provider.is_global {
        return 0.4;
    }
    0.1
}

#[must_use]
pub fn provider_geography_tier(
    consumer_location: Option<&str>,
    provider_location: Option<&str>,
) -> CompiledProviderGeographyTier {
    let consumer = parse_location_descriptor(consumer_location);
    let provider = parse_location_descriptor(provider_location);
    if consumer.is_subnational
        && provider.is_subnational
        && consumer.canonical.is_some()
        && consumer.canonical == provider.canonical
    {
        return CompiledProviderGeographyTier::LocalSubnational;
    }
    if consumer.country_code.is_some() && consumer.country_code == provider.country_code {
        return CompiledProviderGeographyTier::SameCountry;
    }
    if !provider.is_global
        && consumer.region_group.is_some()
        && consumer.region_group == provider.region_group
    {
        return CompiledProviderGeographyTier::SameRegion;
    }
    if provider.is_global {
        return CompiledProviderGeographyTier::Global;
    }
    CompiledProviderGeographyTier::Other
}

#[must_use]
pub fn provider_geography_tier_rank(tier: CompiledProviderGeographyTier) -> u8 {
    match tier {
        CompiledProviderGeographyTier::LocalSubnational => 0,
        CompiledProviderGeographyTier::SameCountry => 1,
        CompiledProviderGeographyTier::SameRegion => 2,
        CompiledProviderGeographyTier::Global => 3,
        CompiledProviderGeographyTier::Other => 4,
    }
}

fn parse_location_descriptor(location: Option<&str>) -> LocationDescriptor {
    let canonical = location
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_ascii_uppercase().replace('_', "-"));
    let Some(canonical) = canonical else {
        return LocationDescriptor {
            canonical: None,
            country_code: None,
            region_group: None,
            is_subnational: false,
            is_global: false,
        };
    };

    let is_global = canonical == "GLO" || canonical == "ROW";
    let country_code = extract_country_code(&canonical);
    let is_subnational = canonical.contains('-') && country_code.is_some();
    let region_group = region_group_from_code(&canonical)
        .or_else(|| country_code.as_deref().and_then(region_group_from_code));
    LocationDescriptor {
        canonical: Some(canonical),
        country_code,
        region_group,
        is_subnational,
        is_global,
    }
}

fn extract_country_code(location: &str) -> Option<String> {
    if location == "GLO" {
        return None;
    }
    let token = location
        .split(['-', '_', ' '])
        .next()
        .map(str::trim)
        .unwrap_or_default();
    if token.len() == 2 && token.chars().all(|chr| chr.is_ascii_alphabetic()) {
        Some(token.to_owned())
    } else {
        None
    }
}

fn region_group_from_code(code: &str) -> Option<&'static str> {
    match code {
        "GLO" | "ROW" => Some("GLOBAL"),
        "RER" | "EU" | "EU27" | "EU28" | "EFTA" | "WEU" | "EEU" | "AT" | "BE" | "BG" | "CH"
        | "CY" | "CZ" | "DE" | "DK" | "EE" | "ES" | "FI" | "FR" | "GB" | "GR" | "HR" | "HU"
        | "IE" | "IS" | "IT" | "LI" | "LT" | "LU" | "LV" | "MT" | "NL" | "NO" | "PL" | "PT"
        | "RO" | "SE" | "SI" | "SK" => Some("EUROPE"),
        "APAC" | "RAS" | "SAS" | "EAS" | "OCE" | "CN" | "JP" | "KR" | "IN" | "AU" | "NZ" | "ID"
        | "TH" | "VN" | "MY" | "SG" | "PH" | "PK" | "BD" => Some("APAC"),
        "RNA" | "NAM" | "US" | "CA" | "MX" => Some("NORTH_AMERICA"),
        "RLA" | "LATAM" | "BR" | "AR" | "CL" | "CO" | "PE" | "UY" | "PY" | "BO" | "EC" | "VE"
        | "CR" | "GT" | "HN" | "NI" | "SV" | "PA" | "DO" | "CU" => Some("LATAM"),
        "RAF" | "AFR" | "ZA" | "EG" | "NG" | "KE" | "GH" | "DZ" | "MA" | "TN" | "ET" | "TZ"
        | "UG" => Some("AFRICA"),
        "RME" | "MEA" | "AE" | "SA" | "QA" | "KW" | "OM" | "BH" | "IL" | "TR" | "IR" | "IQ"
        | "JO" | "LB" => Some("MIDDLE_EAST"),
        _ => None,
    }
}

#[must_use]
pub fn location_granularity_label(location: Option<&str>) -> &'static str {
    let Some(location) = location.map(str::trim).filter(|value| !value.is_empty()) else {
        return "unspecified";
    };
    let descriptor = parse_location_descriptor(Some(location));
    if descriptor.is_global {
        "global"
    } else if descriptor.is_subnational {
        "subnational"
    } else if descriptor.country_code.is_some() {
        "country"
    } else if descriptor.region_group.is_some() {
        "region"
    } else {
        "unknown"
    }
}

#[must_use]
pub fn normalize_usable_supply_region_location(location: Option<&str>) -> Option<String> {
    let descriptor = parse_location_descriptor(location);
    location_descriptor_is_usable(&descriptor)
        .then_some(descriptor.canonical)
        .flatten()
}

fn location_descriptor_is_usable(descriptor: &LocationDescriptor) -> bool {
    descriptor.is_global || descriptor.country_code.is_some() || descriptor.region_group.is_some()
}
