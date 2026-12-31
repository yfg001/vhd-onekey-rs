//! 程序自校验（防篡改）。
//!
//! 思路：程序里留一个固定长度的“校验槽”，发布前由 `tools\mark-integrity.ps1`
//! 把**整文件的 SHA-256（计算时把校验槽本身清零）**写进去。
//! 运行时读自身文件 -> 找到槽 -> 先清零 -> 再算一次 -> 与槽里的值比对。
//! 只要 exe 被替换、加壳、打补丁、改资源，哈希就对不上。
//!
//! 说明：
//! * 槽里全 0 表示“未打标记的开发构建”，返回 `Unsigned`，不报警。
//! * 代码签名（signtool）会改文件，必须在签名**之后**再执行一次打标记脚本。
//! * 这只是提示与取证线索，不是版权保护：真想改的人可以连校验一起改掉。

use std::path::PathBuf;

/// 校验槽的标签，后接 32 字节哈希。
const MARKER: &[u8] = b"VHDXTOOL-INTEGRITY-V1#";

/// 校验槽本体：标签 + 32 字节（初始全 0）。
///
/// `#[used]` 保证链接器不把它优化掉；`#[no_mangle]` 避免名字被改写后定位不到
/// （定位其实靠标签字节，不靠符号名，这里只是双保险）。
#[used]
#[no_mangle]
pub static VHD1K_INTEGRITY_SLOT: [u8; 54] =
    *b"VHDXTOOL-INTEGRITY-V1#\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0";

/// 自检结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Integrity {
    /// 校验通过。
    Ok,
    /// 文件被改动过。
    Modified,
    /// 没有写入校验值（开发构建或未打标记的版本）。
    Unsigned,
    /// 读不到自身文件。
    Unreadable(String),
}

impl Integrity {
    pub fn describe(&self) -> String {
        match self {
            Integrity::Ok => format!("程序完整性：校验通过（v{}）", env!("CARGO_PKG_VERSION")),
            Integrity::Unsigned => "程序完整性：未写入校验值（开发构建）".to_string(),
            Integrity::Modified => {
                "程序完整性：校验失败——文件已被修改，非官方版本，请从原始发布包重新获取".to_string()
            }
            Integrity::Unreadable(e) => format!("程序完整性：无法读取自身文件（{e}）"),
        }
    }
}

/// 读自身、定位校验槽、比对哈希。
pub fn check() -> Integrity {
    let Ok(exe) = std::env::current_exe() else {
        return Integrity::Unreadable("取不到自身路径".to_string());
    };
    check_file(&exe).unwrap_or_else(Integrity::Unreadable)
}

/// 对指定文件做同样的校验（CLI 可用它校验别的副本）。
pub fn check_file(path: &PathBuf) -> Result<Integrity, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let Some(pos) = find(&data, MARKER) else {
        return Ok(Integrity::Unsigned);
    };
    let start = pos + MARKER.len();
    if start + 32 > data.len() {
        return Ok(Integrity::Unsigned);
    }
    let expected: [u8; 32] = data[start..start + 32].try_into().unwrap();
    if expected == [0u8; 32] {
        return Ok(Integrity::Unsigned);
    }
    let mut for_hash = data;
    for b in &mut for_hash[start..start + 32] {
        *b = 0;
    }
    let actual = sha256(&for_hash);
    Ok(if actual == expected {
        Integrity::Ok
    } else {
        Integrity::Modified
    })
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}

// ---------------------------------------------------------------- SHA-256
// 自带实现，避免为一次哈希引入第三方 crate（离线构建也要能跑）。

const H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// 计算 SHA-256，返回 32 字节摘要。
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = H0;
    let bitlen = (data.len() as u64).wrapping_mul(8);

    let mut msg = Vec::with_capacity(data.len() + 72);
    msg.extend_from_slice(data);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bitlen.to_be_bytes());

    for chunk in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                chunk[i * 4],
                chunk[i * 4 + 1],
                chunk[i * 4 + 2],
                chunk[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh) =
            (h[0], h[1], h[2], h[3], h[4], h[5], h[6], h[7]);
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn sha256_vectors() {
        assert_eq!(
            hex(&sha256(b"")),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            hex(&sha256(b"abc")),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        // 跨块边界（56/64/1000 字节）也要对
        assert_eq!(
            hex(&sha256(&vec![b'a'; 1000])),
            "41edece42d63e8d9bf515a9ba6932e1c20cbc9f5a5d134645adb5db1b9737ea3"
        );
    }
}