//! Time zones (decision 0035): the ones the viewer can pick, from the
//! system's time zone data, and putting the chosen one in use.

use std::path::{Path, PathBuf};

/// The box's /etc/localtime (the root is read-only) points here; no other
/// computer's does.
const LOCALTIME: &str = "/run/localtime";

/// A time zone, as zone.tab lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Zone {
    /// "America/Argentina/Buenos_Aires"
    pub id: String,
    /// "France"
    pub country: String,
    /// Its country's ISO 3166 code: "FR".
    pub code: String,
}

impl Zone {
    /// "America"
    pub fn region(&self) -> &str {
        self.id.split('/').next().unwrap_or_default()
    }

    pub fn city(&self) -> String {
        city(&self.id)
    }
}

/// "Buenos Aires" of "America/Argentina/Buenos_Aires".
pub fn city(id: &str) -> String {
    id.rsplit('/').next().unwrap_or(id).replace('_', " ")
}

fn dir() -> PathBuf {
    std::env::var_os("MATTE_ZONEINFO").map_or("/usr/share/zoneinfo".into(), PathBuf::from)
}

/// Every zone, by region, then city; none without time zone data.
pub fn list() -> Vec<Zone> {
    let read = |f| std::fs::read_to_string(dir().join(f)).unwrap_or_default();
    parse(&read("zone.tab"), &read("iso3166.tab"))
}

fn parse(zones: &str, countries: &str) -> Vec<Zone> {
    fn rows(s: &str) -> impl Iterator<Item = Vec<&str>> {
        s.lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| l.split('\t').collect())
    }
    let name = |code: &str| {
        rows(countries)
            .find(|r| r[0] == code)
            .and_then(|r| r.get(1).map(|n| n.to_string()))
            .unwrap_or_default()
    };
    let mut out: Vec<Zone> = rows(zones)
        .filter_map(|r| {
            Some(Zone {
                id: r.get(2).filter(|z| valid(z))?.to_string(),
                country: name(r[0]),
                code: r[0].to_string(),
            })
        })
        .collect();
    out.sort_by_cached_key(|z| (z.region().to_string(), z.city()));
    out
}

/// The countries of `region` ("Europe"), by name: (code, name, its zones
/// there). A country is in every region it has a zone in.
pub fn countries<'a>(all: &'a [Zone], region: &str) -> Vec<(String, String, Vec<&'a Zone>)> {
    let mut out: Vec<(String, String, Vec<&Zone>)> = Vec::new();
    for z in all.iter().filter(|z| z.region() == region) {
        match out.iter_mut().find(|c| c.0 == z.code) {
            Some(c) => c.2.push(z),
            None => out.push((z.code.clone(), z.country.clone(), vec![z])),
        }
    }
    out.sort_by(|a, b| a.1.cmp(&b.1));
    out
}

/// The keyboard layout most keyboards sold in country `code` have, of
/// those the box has (decision 0018), if not US QWERTY.
pub fn keyboard_of(code: &str) -> Option<crate::KeyboardLayout> {
    match code {
        "FR" | "BE" | "MC" | "LU" => Some(crate::KeyboardLayout::French),
        "DE" | "AT" | "CH" | "LI" => Some(crate::KeyboardLayout::German),
        _ => None,
    }
}

/// A zone's name, and nothing that leads out of the data's folder.
fn valid(id: &str) -> bool {
    !id.is_empty()
        && id.split('/').all(|p| {
            !p.is_empty()
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-+".contains(&b))
        })
}

/// Use zone `id` (`None`: UTC) in this process, and in those started from
/// now on. Only on the box: elsewhere, the computer's own zone stays.
pub fn apply(id: Option<&str>) {
    let on_box =
        std::fs::read_link("/etc/localtime").is_ok_and(|l| l == Path::new("../run/localtime"));
    if !on_box {
        return;
    }
    if let Err(e) = link(&dir(), Path::new(LOCALTIME), id) {
        log::error!("time zone: {e}");
    }
    extern "C" {
        fn tzset();
    }
    // Reads /etc/localtime again, under the C library's own lock.
    unsafe { tzset() };
}

/// Point `at` to the zone's file; nothing there is UTC.
fn link(zones: &Path, at: &Path, id: Option<&str>) -> std::io::Result<()> {
    let file = id
        .filter(|z| valid(z))
        .map(|z| zones.join(z))
        .filter(|f| f.is_file());
    let Some(file) = file else {
        if let Some(id) = id {
            log::warn!("time zone: {id} isn't known: UTC");
        }
        return match std::fs::remove_file(at) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    };
    let tmp = at.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(file, &tmp)?;
    std::fs::rename(&tmp, at)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zones_by_region_and_city_with_their_country() {
        let l = parse(
            "# comment\nFR\t+4852+00220\tEurope/Paris\nAR\t-3436-05827\tAmerica/Argentina/Buenos_Aires\tBuenos Aires (BA, CF)\nDE\t+5230+01322\tEurope/Berlin\tmost of Germany\nXX\t+0\t../../etc/passwd\nbad\n",
            "# comment\nFR\tFrance\nDE\tGermany\nAR\tArgentina\n",
        );
        let got: Vec<_> = l
            .iter()
            .map(|z| (z.region(), z.city(), z.country.as_str()))
            .collect();
        assert_eq!(
            got,
            [
                ("America", "Buenos Aires".into(), "Argentina"),
                ("Europe", "Berlin".into(), "Germany"),
                ("Europe", "Paris".into(), "France"),
            ]
        );
    }

    #[test]
    fn countries_of_a_region_with_their_zones() {
        let l = parse(
            "US\t+0\tAmerica/New_York\nUS\t+0\tAmerica/Chicago\nAR\t+0\tAmerica/Argentina/Buenos_Aires\nFR\t+0\tEurope/Paris\n",
            "US\tUnited States\nAR\tArgentina\nFR\tFrance\n",
        );
        let c = countries(&l, "America");
        let got: Vec<_> = c
            .iter()
            .map(|c| (c.0.as_str(), c.1.as_str(), c.2.len()))
            .collect();
        assert_eq!(got, [("AR", "Argentina", 1), ("US", "United States", 2)]);
        assert_eq!(keyboard_of("BE"), Some(crate::KeyboardLayout::French));
        assert_eq!(keyboard_of("US"), None);
    }

    #[test]
    fn the_link_follows_the_choice() {
        let d = std::env::temp_dir().join(format!("matte-zones-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("Europe")).unwrap();
        std::fs::write(d.join("Europe/Paris"), "TZif").unwrap();
        let at = d.join("localtime");
        link(&d, &at, None).unwrap();
        assert!(!at.exists());
        for _ in 0..2 {
            link(&d, &at, Some("Europe/Paris")).unwrap();
            assert_eq!(std::fs::read_link(&at).unwrap(), d.join("Europe/Paris"));
        }
        for unknown in ["Europe/Nowhere", "Europe", "../localtime", ""] {
            link(&d, &at, Some("Europe/Paris")).unwrap();
            link(&d, &at, Some(unknown)).unwrap();
            assert!(std::fs::read_link(&at).is_err(), "{unknown}: UTC");
        }
        std::fs::remove_dir_all(d).unwrap();
    }
}
