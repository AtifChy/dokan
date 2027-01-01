pub const SHIM_CONFIG_LIMIT: u64 = 64 * 1024;
pub(crate) const HEADER: [u16; 2] = [0x4b44, 3];

/// The only data the executable needs from its sidecar.
pub struct Config<'a> {
    pub target: &'a [u16],
    pub prefix: &'a [u16],
    pub suffix: &'a [u16],
}

/// Read three NUL-terminated UTF-16 fields from the versioned sidecar.
pub fn parse_config(units: &[u16]) -> Option<Config<'_>> {
    if units.len() > SHIM_CONFIG_LIMIT as usize / 2 {
        return None;
    }
    let [magic, version, rest @ ..] = units else {
        return None;
    };
    if *magic != HEADER[0] || *version != HEADER[1] {
        return None;
    }
    let mut fields = rest.split(|&unit| unit == 0);
    let target = fields.next()?;
    let prefix = fields.next()?;
    let suffix = fields.next()?;
    if target.is_empty() || !fields.next()?.is_empty() || fields.next().is_some() {
        return None;
    }
    Some(Config {
        target,
        prefix,
        suffix,
    })
}
