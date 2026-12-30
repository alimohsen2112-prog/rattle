/// Windows compatibility: hash the exact running PE executable. The source stamp is joined
/// with this digest, so only byte-identical builds share cache entries.
#[cfg(windows)]
fn linker_build_id() -> Result<String, String> {
    use std::io::Read;
    let path = std::env::current_exe()
        .map_err(|e| format!("cannot locate the running Windows executable: {e}"))?;
    let mut exe = std::fs::File::open(&path)
        .map_err(|e| format!("cannot read the running Windows executable {}: {e}", path.display()))?;
    let mut hash = antt_bytes::hash::Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = exe.read(&mut buffer)
            .map_err(|e| format!("cannot hash the running Windows executable: {e}"))?;
        if n == 0 { break; }
        hash.update(&buffer[..n]);
    }
    Ok(format!("pe-sha256-{}", hash.finish().to_hex()))
}
