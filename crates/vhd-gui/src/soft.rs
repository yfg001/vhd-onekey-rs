//! 纯软件渲染（GDI）兜底。
//!
//! 为什么需要：精简 PE 里没有 D3D12/Vulkan，也没有 WARP，wgpu 枚举不到任何适配器，
//! 界面根本起不来。而用户明确不要那个 20MB 的 Mesa opengl32.dll。
//! 于是这里自己写一条「CPU 画三角 + StretchDIBits 贴到窗口」的路径：
//! 只用 gdi32/user32，任何 Windows/PE 都有，不需要任何额外 DLL。
//!
//! 界面代码与 wgpu 模式完全同一份（`App::draw`），所以功能、布局不会有差异，
//! 只是着色由 CPU 完成，滚动会慢一点。

#![allow(clippy::upper_case_acronyms)] // 这些别名与 Windows SDK 的类型名逐字对应，保持大写便于对照头文件与官方文档

use std::collections::HashMap;
use std::ffi::c_void;
use std::ptr::null_mut;

use eframe::egui;

// ---------------- Win32 绑定（只声明用到的） ----------------

type HWND = *mut c_void;
type HDC = *mut c_void;
type HINSTANCE = *mut c_void;
type WPARAM = usize;
type LPARAM = isize;
type LRESULT = isize;

#[repr(C)]
struct POINT {
    x: i32,
    y: i32,
}

#[repr(C)]
struct RECT {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[repr(C)]
struct MSG {
    hwnd: HWND,
    message: u32,
    w_param: WPARAM,
    l_param: LPARAM,
    time: u32,
    pt: POINT,
}

#[repr(C)]
struct WNDCLASSW {
    style: u32,
    lpfn_wnd_proc: Option<unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>,
    cb_cls_extra: i32,
    cb_wnd_extra: i32,
    h_instance: HINSTANCE,
    h_icon: *mut c_void,
    h_cursor: *mut c_void,
    hbr_background: *mut c_void,
    lpsz_menu_name: *const u16,
    lpsz_class_name: *const u16,
}

#[repr(C)]
struct PAINTSTRUCT {
    hdc: HDC,
    f_erase: i32,
    rc_paint: RECT,
    f_restore: i32,
    f_inc_update: i32,
    rgb_reserved: [u8; 32],
}

#[repr(C)]
struct BITMAPINFOHEADER {
    bi_size: u32,
    bi_width: i32,
    bi_height: i32,
    bi_planes: u16,
    bi_bit_count: u16,
    bi_compression: u32,
    bi_size_image: u32,
    bi_x_pels_per_meter: i32,
    bi_y_pels_per_meter: i32,
    bi_clr_used: u32,
    bi_clr_important: u32,
}

#[repr(C)]
struct BITMAPINFO {
    header: BITMAPINFOHEADER,
    colors: [u32; 3],
}

#[link(name = "user32")]
extern "system" {
    fn RegisterClassW(class: *const WNDCLASSW) -> u16;
    fn CreateWindowExW(
        ex_style: u32,
        class_name: *const u16,
        window_name: *const u16,
        style: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        parent: HWND,
        menu: *mut c_void,
        instance: HINSTANCE,
        param: *mut c_void,
    ) -> HWND;
    fn DefWindowProcW(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT;
    fn ShowWindow(hwnd: HWND, cmd: i32) -> i32;
    fn UpdateWindow(hwnd: HWND) -> i32;
    fn GetMessageW(msg: *mut MSG, hwnd: HWND, min: u32, max: u32) -> i32;
    fn PeekMessageW(msg: *mut MSG, hwnd: HWND, min: u32, max: u32, remove: u32) -> i32;
    fn TranslateMessage(msg: *const MSG) -> i32;
    fn DispatchMessageW(msg: *const MSG) -> LRESULT;
    fn PostQuitMessage(code: i32);
    fn BeginPaint(hwnd: HWND, ps: *mut PAINTSTRUCT) -> HDC;
    fn EndPaint(hwnd: HWND, ps: *const PAINTSTRUCT) -> i32;
    fn GetClientRect(hwnd: HWND, rect: *mut RECT) -> i32;
    fn GetDC(hwnd: HWND) -> HDC;
    fn ReleaseDC(hwnd: HWND, hdc: HDC) -> i32;
    fn SetTimer(hwnd: HWND, id: usize, ms: u32, cb: *mut c_void) -> usize;
    fn KillTimer(hwnd: HWND, id: usize) -> i32;
    fn GetKeyState(vk: i32) -> i16;
    fn OpenClipboard(hwnd: HWND) -> i32;
    fn CloseClipboard() -> i32;
    fn GetClipboardData(format: u32) -> *mut c_void;
    fn IsClipboardFormatAvailable(format: u32) -> i32;
        fn LoadCursorW(instance: HINSTANCE, name: *const u16) -> *mut c_void;
}

#[link(name = "kernel32")]
extern "system" {
    fn GlobalLock(handle: *mut c_void) -> *mut c_void;
    fn GlobalUnlock(handle: *mut c_void) -> i32;
    fn GetModuleHandleW(name: *const u16) -> HINSTANCE;
}

#[link(name = "gdi32")]
extern "system" {
    fn StretchDIBits(
        hdc: HDC,
        x_dest: i32,
        y_dest: i32,
        w_dest: i32,
        h_dest: i32,
        x_src: i32,
        y_src: i32,
        w_src: i32,
        h_src: i32,
        bits: *const c_void,
        bmi: *const BITMAPINFO,
        usage: u32,
        rop: u32,
    ) -> i32;
}

const WS_OVERLAPPEDWINDOW: u32 = 0x00CF_0000;
const SW_SHOW: i32 = 5;
const PM_REMOVE: u32 = 1;
const WM_QUIT: u32 = 0x0012;
const WM_DESTROY: u32 = 0x0002;
const WM_SIZE: u32 = 0x0005;
const WM_PAINT: u32 = 0x000F;
const WM_TIMER: u32 = 0x0113;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_MOUSEWHEEL: u32 = 0x020A;
const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_CHAR: u32 = 0x0102;
const WM_ERASEBKGND: u32 = 0x0014;
const WM_SETFOCUS: u32 = 0x0007;
const WM_KILLFOCUS: u32 = 0x0008;
const CF_UNICODETEXT: u32 = 13;
const IDC_ARROW: *const u16 = 32512 as *const u16;

// ---------------- 软件渲染器 ----------------

struct Tex {
    w: usize,
    h: usize,
    /// 预乘 alpha 的 RGBA
    px: Vec<[u8; 4]>,
}

struct Soft {
    w: usize,
    h: usize,
    /// 预乘 alpha 的 BGRA（StretchDIBits 直接吃这个顺序）
    buf: Vec<u32>,
    tex: HashMap<egui::TextureId, Tex>,
}

impl Soft {
    fn new(w: usize, h: usize) -> Self {
        Self {
            w,
            h,
            buf: vec![0xFF_FF_FF_FF; w * h],
            tex: HashMap::new(),
        }
    }

    fn resize(&mut self, w: usize, h: usize) {
        if w == self.w && h == self.h {
            return;
        }
        self.w = w;
        self.h = h;
        self.buf = vec![0xFF_FF_FF_FF; w * h];
    }

    fn clear(&mut self, color: egui::Color32) {
        let p = pack(color);
        self.buf.fill(p);
    }

    fn apply(&mut self, delta: &egui::TexturesDelta) {
        for (id, image_delta) in &delta.set {
            let [iw, ih] = image_delta.image.size();
            let colors: Vec<egui::Color32> = match &image_delta.image {
                egui::ImageData::Color(c) => c.pixels.to_vec(),
                egui::ImageData::Font(f) => f.srgba_pixels(None).collect(),
            };
            let src: Vec<[u8; 4]> = colors
                .iter()
                .map(|c| {
                    // Color32 本身就是预乘 alpha 的 sRGB
                    [c.r(), c.g(), c.b(), c.a()]
                })
                .collect();
            match &image_delta.pos {
                None => {
                    self.tex.insert(*id, Tex { w: iw, h: ih, px: src });
                }
                Some([ox, oy]) => {
                    if let Some(t) = self.tex.get_mut(id) {
                        for y in 0..ih {
                            for x in 0..iw {
                                let (tx, ty) = (ox + x, oy + y);
                                if tx < t.w && ty < t.h {
                                    t.px[ty * t.w + tx] = src[y * iw + x];
                                }
                            }
                        }
                    }
                }
            }
        }
        for id in &delta.free {
            self.tex.remove(id);
        }
    }

    fn paint(&mut self, prims: &[egui::ClippedPrimitive]) {
        for p in prims {
            let egui::epaint::Primitive::Mesh(mesh) = &p.primitive else {
                continue; // 我们没有 paint callback
            };
            let Some(tex) = self.tex.get(&mesh.texture_id) else {
                continue;
            };
            let clip = p.clip_rect;
            for tri in mesh.indices.as_chunks::<3>().0 {
                // 直接取三个顶点：以前每个三角形临时建一个 Vec<&Vertex>，
                // 一帧几千个三角形就是几千次堆分配，PE 那种慢机器上很吃亏。
                triangle(
                    &mut self.buf,
                    self.w,
                    self.h,
                    &mesh.vertices[tri[0] as usize],
                    &mesh.vertices[tri[1] as usize],
                    &mesh.vertices[tri[2] as usize],
                    clip,
                    tex,
                );
            }
        }
    }
}

/// 光栅化一个三角形 —— 软渲染的绝对热点。
///
/// 逐像素的账是这么省的（几何上与原式完全等价，只是换了算法形式）：
/// - 重心坐标对屏幕坐标是线性的：`w0` 展开后 `fx*fy` 项正好抵消，得到
///   `w0 = inv*(A0 + B0*fx + C0*fy)`，每行起点算一次、行内每像素两次加法；
/// - 顶点色和 uv 同样是屏幕坐标的仿射函数，同样按行起点算一次、行内只加常数；
/// - 双线性采样换成 8 位定点（`>>16` 收尾），不再逐像素 `floor` 和 `/255`；
/// - 混合用整数 `div255`，省掉每像素六次浮点除法；
/// - uv 三个顶点相同的纯色图元（面板底、分隔线、边框这些大面积）每三角形只采一次；
/// - 顶点色三个顶点相同的（文字、纯色块，占绝大多数）直接常量，不再插值。
#[allow(clippy::too_many_arguments)]
fn triangle(
    buf: &mut [u32],
    bw: usize,
    bh: usize,
    v0: &egui::epaint::Vertex,
    v1: &egui::epaint::Vertex,
    v2: &egui::epaint::Vertex,
    clip: egui::Rect,
    tex: &Tex,
) {
    let (x0, y0) = (v0.pos.x, v0.pos.y);
    let (x1, y1) = (v1.pos.x, v1.pos.y);
    let (x2, y2) = (v2.pos.x, v2.pos.y);
    let area = (x1 - x0) * (y2 - y0) - (x2 - x0) * (y1 - y0);
    if area.abs() < 1e-6 {
        return;
    }
    let min_x = x0.min(x1).min(x2).max(clip.min.x).max(0.0) as i32;
    let max_x = (x0.max(x1).max(x2).min(clip.max.x) as i32 + 1).min(bw as i32);
    let min_y = y0.min(y1).min(y2).max(clip.min.y).max(0.0) as i32;
    let max_y = (y0.max(y1).max(y2).min(clip.max.y) as i32 + 1).min(bh as i32);
    if min_x >= max_x || min_y >= max_y {
        return;
    }
    let inv = 1.0 / area;
    let (pa0, pb0, pc0) = (x1 * y2 - x2 * y1, y1 - y2, x2 - x1);
    let (pa1, pb1, pc1) = (x2 * y0 - x0 * y2, y2 - y0, x0 - x2);
    let dw0 = pb0 * inv;
    let dw1 = pb1 * inv;
    let x_at = min_x as f32 + 0.5;

    // 属性平面：value(x, y) = A + Bx*x + Cy*y（x/y 取像素中心）。
    // value = a2 + (a0-a2)*w0 + (a1-a2)*w1，代入 w0/w1 的一次式展开即可。
    let plane = |a0: f32, a1: f32, a2: f32| -> (f32, f32, f32) {
        let (d0, d1) = (a0 - a2, a1 - a2);
        (
            a2 + (d0 * pa0 + d1 * pa1) * inv,
            (d0 * pb0 + d1 * pb1) * inv,
            (d0 * pc0 + d1 * pc1) * inv,
        )
    };
    let (au, bu, cu) = plane(v0.uv.x, v1.uv.x, v2.uv.x);
    let (av, bv, cv) = plane(v0.uv.y, v1.uv.y, v2.uv.y);
    let du = (bu * 65536.0) as i32;
    let dv = (bv * 65536.0) as i32;
    // 顶点色用 Q8（乘 256 存，用时 >>8），免得每像素小数被截成整数丢精度
    let (ar, br, cr2) = plane(v0.color.r() as f32, v1.color.r() as f32, v2.color.r() as f32);
    let (ag, bg, cg2) = plane(v0.color.g() as f32, v1.color.g() as f32, v2.color.g() as f32);
    let (ab, bb, cb2) = plane(v0.color.b() as f32, v1.color.b() as f32, v2.color.b() as f32);
    let (aa, ba, ca2) = plane(v0.color.a() as f32, v1.color.a() as f32, v2.color.a() as f32);
    let (dr, dg, db, da) = (
        (br * 256.0) as i32,
        (bg * 256.0) as i32,
        (bb * 256.0) as i32,
        (ba * 256.0) as i32,
    );

    // 纯色图元：uv 三顶点一致，纹理值整片相同，每三角形采一次就够了
    let solid = if v0.uv == v1.uv && v1.uv == v2.uv {
        Some(sample_u8(tex, v0.uv))
    } else {
        None
    };
    // 顶点色三顶点一致的（文字、纯色块）不必插值
    let flat = if v0.color == v1.color && v1.color == v2.color {
        Some([
            v0.color.r() as i32,
            v0.color.g() as i32,
            v0.color.b() as i32,
            v0.color.a() as i32,
        ])
    } else {
        None
    };

    for py in min_y..max_y {
        let fy = py as f32 + 0.5;
        let row = py as usize * bw;
        let mut w0 = (pa0 + pb0 * x_at + pc0 * fy) * inv;
        let mut w1 = (pa1 + pb1 * x_at + pc1 * fy) * inv;
        let mut uq = ((au + bu * x_at + cu * fy) * 65536.0) as i32;
        let mut vq = ((av + bv * x_at + cv * fy) * 65536.0) as i32;
        let mut rq = ((ar + br * x_at + cr2 * fy) * 256.0) as i32;
        let mut gq = ((ag + bg * x_at + cg2 * fy) * 256.0) as i32;
        let mut bq = ((ab + bb * x_at + cb2 * fy) * 256.0) as i32;
        let mut aq = ((aa + ba * x_at + ca2 * fy) * 256.0) as i32;
        for px in min_x..max_x {
            let w2 = 1.0 - w0 - w1;
            if w0 >= -0.0001 && w1 >= -0.0001 && w2 >= -0.0001 {
                let (cr, cg, cb, ca) = match flat {
                    Some(c) => (c[0], c[1], c[2], c[3]),
                    None => (
                        (rq >> 8).clamp(0, 255),
                        (gq >> 8).clamp(0, 255),
                        (bq >> 8).clamp(0, 255),
                        (aq >> 8).clamp(0, 255),
                    ),
                };
                let [tr, tg, tb, ta] = match solid {
                    Some(s) => s,
                    None => sample_fix(tex, uq, vq),
                };
                // 顶点色 x 纹理色（都是预乘 alpha）
                let sa = mul255(ca, ta);
                if sa > 0 {
                    let sr = mul255(cr, tr);
                    let sg = mul255(cg, tg);
                    let sb = mul255(cb, tb);
                    let i = row + px as usize;
                    let dst = buf[i];
                    let ia = 255 - sa;
                    let or = sr + div255(((dst >> 16) & 0xFF) as i32 * ia);
                    let og = sg + div255(((dst >> 8) & 0xFF) as i32 * ia);
                    let ob = sb + div255((dst & 0xFF) as i32 * ia);
                    buf[i] = 0xFF00_0000
                        | ((or.min(255) as u32) << 16)
                        | ((og.min(255) as u32) << 8)
                        | (ob.min(255) as u32);
                }
            }
            w0 += dw0;
            w1 += dw1;
            uq += du;
            vq += dv;
            rq += dr;
            gq += dg;
            bq += db;
            aq += da;
        }
    }
}

fn pack(c: egui::Color32) -> u32 {
    0xFF_00_00_00 | (c.r() as u32) << 16 | (c.g() as u32) << 8 | c.b() as u32
}

/// 双线性采样，返回预乘 RGBA（0..1）
fn sample(t: &Tex, uv: egui::Vec2) -> [f32; 4] {
    if t.w == 0 || t.h == 0 {
        return [1.0, 1.0, 1.0, 1.0];
    }
    let x = (uv.x * t.w as f32 - 0.5).max(0.0);
    let y = (uv.y * t.h as f32 - 0.5).max(0.0);
    let x0 = x.floor() as usize;
    let y0 = y.floor() as usize;
    let x1 = (x0 + 1).min(t.w - 1);
    let y1 = (y0 + 1).min(t.h - 1);
    let fx = x - x0 as f32;
    let fy = y - y0 as f32;
    let p00 = t.px[y0.min(t.h - 1) * t.w + x0.min(t.w - 1)];
    let p10 = t.px[y0.min(t.h - 1) * t.w + x1];
    let p01 = t.px[y1 * t.w + x0.min(t.w - 1)];
    let p11 = t.px[y1 * t.w + x1];
    let mut out = [0.0f32; 4];
    for i in 0..4 {
        let a = p00[i] as f32 * (1.0 - fx) + p10[i] as f32 * fx;
        let b = p01[i] as f32 * (1.0 - fx) + p11[i] as f32 * fx;
        out[i] = (a * (1.0 - fy) + b * fy) / 255.0;
    }
    out
}

/// x / 255，四舍五入，纯整数（x 不超过 255*255）
#[inline]
fn div255(x: i32) -> i32 {
    ((x + 128) * 257) >> 16
}

/// 两个 0..255 相乘再 /255
#[inline]
fn mul255(a: i32, b: i32) -> i32 {
    div255(a * b)
}

/// 采一个点，返回预乘 0..255（纯色图元每三角形只算一次）
fn sample_u8(t: &Tex, uv: egui::Pos2) -> [i32; 4] {
    let s = sample(t, egui::vec2(uv.x, uv.y));
    [
        (s[0] * 255.0).round() as i32,
        (s[1] * 255.0).round() as i32,
        (s[2] * 255.0).round() as i32,
        (s[3] * 255.0).round() as i32,
    ]
}

/// 8 位定点双线性采样（逐像素路径）：uv 传 Q16，返回预乘 0..255。
///
/// 与 `sample()` 的浮点版对齐同一套取样点（纹素中心 -0.5），只是把
/// `floor`/`/255` 换成移位，PE 上每像素能省下十几次浮点运算。
#[inline]
fn sample_fix(t: &Tex, uq: i32, vq: i32) -> [i32; 4] {
    if t.w == 0 || t.h == 0 {
        return [255, 255, 255, 255];
    }
    // Q16 uv -> Q8 纹素坐标，减半纹素对齐纹素中心
    let ux = (((uq as i64 * t.w as i64) >> 8) as i32 - 128).max(0);
    let uy = (((vq as i64 * t.h as i64) >> 8) as i32 - 128).max(0);
    let x0 = ((ux >> 8) as usize).min(t.w - 1);
    let y0 = ((uy >> 8) as usize).min(t.h - 1);
    let fx = ux & 255;
    let fy = uy & 255;
    let x1 = (x0 + 1).min(t.w - 1);
    let y1 = (y0 + 1).min(t.h - 1);
    let r0 = y0 * t.w;
    let r1 = y1 * t.w;
    let p00 = t.px[r0 + x0];
    let p10 = t.px[r0 + x1];
    let p01 = t.px[r1 + x0];
    let p11 = t.px[r1 + x1];
    let w00 = (256 - fx) * (256 - fy);
    let w10 = fx * (256 - fy);
    let w01 = (256 - fx) * fy;
    let w11 = fx * fy;
    let mut out = [0i32; 4];
    for i in 0..4 {
        let (a, b, c, d) = (
            p00[i] as i32,
            p10[i] as i32,
            p01[i] as i32,
            p11[i] as i32,
        );
        out[i] = (a * w00 + b * w10 + c * w01 + d * w11) >> 16;
    }
    out
}

// ---------------- 窗口 + 消息循环 ----------------

/// 客户区尺寸（物理像素），wnd_proc 写、frame() 读。
static VW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
static VH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);
/// 是否需要重画。
static DIRTY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
/// 上一帧耗时（毫秒）：慢帧就别再按 60fps 排动画，省下的时间留给响应输入。
static LAST_FRAME_MS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// 设了 `VHD1K_FRAME_TRACE` 就逐帧把耗时写进日志（含界面/光栅/贴屏三段占比），
/// 现场排查卡顿直接看数字；平时不设就完全不做这件事。
fn frame_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("VHD1K_FRAME_TRACE").is_some())
}
/// 窗口是否持有焦点。
static FOCUSED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);
static MOUSE_X: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
static MOUSE_Y: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
/// 窗口是否还该继续跑。只有「自己的窗口被销毁」才算退出：
/// rfd 打开/关闭 COM 文件对话框时会 PostQuitMessage，那个 WM_QUIT 不是退出信号。
static RUNNING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

/// 输入事件队列：wnd_proc 只往里塞，frame() 只在开帧前取一次。
///
/// 这里必须和界面状态分开：点「浏览…」时 rfd 会在 UI 帧内部再跑一层消息循环，
/// wnd_proc 会重入。早先 wnd_proc 直接借 UI（RefCell<Option<Ui>>），于是撞上
/// `frame()` 正持有的借用簿记，panic 成 `RefCell already borrowed`；
/// 而 panic 不能跨 extern "system" 边界展开，进程只能整个消失——
/// 外部看到的就是「点浏览…界面直接退出」。
static EVENTS: std::sync::Mutex<Vec<egui::Event>> = std::sync::Mutex::new(Vec::new());

/// 帧缓冲。单独加锁，frame() 只在真正光栅化那一步持有；
/// 那一步不会弹对话框，所以 wnd_proc 里 try_lock 足够（拿不到就跳过一次贴图）。
static SOFT: std::sync::OnceLock<std::sync::Mutex<Soft>> = std::sync::OnceLock::new();

struct Ui {
    ctx: egui::Context,
    app: crate::App,
}

thread_local! {
    static UI: std::cell::RefCell<Option<Ui>> = const { std::cell::RefCell::new(None) };
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}
/// 读当前修饰键状态：比跟踪 WM_KEYUP 更省事，也更准。
fn current_modifiers() -> egui::Modifiers {
    unsafe {
        egui::Modifiers {
            alt: GetKeyState(0x12) < 0,
            ctrl: GetKeyState(0x11) < 0,
            shift: GetKeyState(0x10) < 0,
            mac_cmd: false,
            command: GetKeyState(0x11) < 0,
        }
    }
}

fn push_event(ev: egui::Event) {
    if let Ok(mut q) = EVENTS.lock() {
        q.push(ev);
    }
    DIRTY.store(true, std::sync::atomic::Ordering::SeqCst);
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = std::mem::zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Some(lock) = SOFT.get() {
                if let Ok(soft) = lock.try_lock() {
                    blit(hdc, &soft);
                }
            }
            EndPaint(hwnd, &ps);
            DIRTY.store(true, std::sync::atomic::Ordering::SeqCst); // 之后补一次完整重绘
            0
        }
        WM_ERASEBKGND => 1,
        WM_SIZE => {
            let mut rc: RECT = std::mem::zeroed();
            GetClientRect(hwnd, &mut rc);
            VW.store((rc.right - rc.left).max(1) as u32, std::sync::atomic::Ordering::SeqCst);
            VH.store((rc.bottom - rc.top).max(1) as u32, std::sync::atomic::Ordering::SeqCst);
            DIRTY.store(true, std::sync::atomic::Ordering::SeqCst);
            0
        }
        WM_MOUSEMOVE => {
            let x = (lp & 0xFFFF) as i16 as f32;
            let y = ((lp >> 16) & 0xFFFF) as i16 as f32;
            MOUSE_X.store(x as i32, std::sync::atomic::Ordering::SeqCst);
            MOUSE_Y.store(y as i32, std::sync::atomic::Ordering::SeqCst);
            push_event(egui::Event::PointerMoved(egui::pos2(x, y)));
            0
        }
        WM_LBUTTONDOWN | WM_LBUTTONUP | WM_RBUTTONDOWN | WM_RBUTTONUP => {
            let x = (lp & 0xFFFF) as i16 as f32;
            let y = ((lp >> 16) & 0xFFFF) as i16 as f32;
            MOUSE_X.store(x as i32, std::sync::atomic::Ordering::SeqCst);
            MOUSE_Y.store(y as i32, std::sync::atomic::Ordering::SeqCst);
            let button = if msg == WM_RBUTTONDOWN || msg == WM_RBUTTONUP {
                egui::PointerButton::Secondary
            } else {
                egui::PointerButton::Primary
            };
            let pressed = msg == WM_LBUTTONDOWN || msg == WM_RBUTTONDOWN;
            let pos = egui::pos2(x, y);
            push_event(egui::Event::PointerMoved(pos));
            push_event(egui::Event::PointerButton {
                pos,
                button,
                pressed,
                modifiers: current_modifiers(),
            });
            0
        }
        WM_MOUSEWHEEL => {
            let delta = ((wp >> 16) as i16 as f32) / 120.0;
            push_event(egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, delta),
                modifiers: current_modifiers(),
            });
            0
        }
        WM_KEYDOWN | WM_KEYUP => {
            let pressed = msg == WM_KEYDOWN;
            let vk = wp as i32;
            // Ctrl+V 走剪贴板：PE 里没有输入法，粘中文路径只能靠它
            if pressed && vk == 0x56 && current_modifiers().ctrl {
                if let Some(text) = clipboard_text(hwnd) {
                    push_event(egui::Event::Paste(text));
                }
                return 0;
            }
            if pressed && vk == 0x43 && current_modifiers().ctrl {
                push_event(egui::Event::Copy);
                return 0;
            }
            match map_key(vk) {
                Some(key) => {
                    push_event(egui::Event::Key {
                        key,
                        physical_key: None,
                        pressed,
                        repeat: false,
                        modifiers: current_modifiers(),
                    });
                    0
                }
                None => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
        WM_CHAR => {
            match char::from_u32(wp as u32) {
                Some(c) if !c.is_control() || c == '\t' || c == '\n' => {
                    push_event(egui::Event::Text(c.to_string()));
                    0
                }
                _ => DefWindowProcW(hwnd, msg, wp, lp),
            }
        }
        WM_SETFOCUS => {
            FOCUSED.store(true, std::sync::atomic::Ordering::SeqCst);
            push_event(egui::Event::WindowFocused(true));
            0
        }
        WM_KILLFOCUS => {
            FOCUSED.store(false, std::sync::atomic::Ordering::SeqCst);
            push_event(egui::Event::WindowFocused(false));
            0
        }
        WM_TIMER => {
            DIRTY.store(true, std::sync::atomic::Ordering::SeqCst);
            0
        }
        WM_DESTROY => {
            RUNNING.store(false, std::sync::atomic::Ordering::SeqCst);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn blit(hdc: HDC, soft: &Soft) {
    if soft.w == 0 || soft.h == 0 {
        return;
    }
    let bmi = BITMAPINFO {
        header: BITMAPINFOHEADER {
            bi_size: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            bi_width: soft.w as i32,
            bi_height: -(soft.h as i32), // 负数 = 自上而下
            bi_planes: 1,
            bi_bit_count: 32,
            bi_compression: 0,
            bi_size_image: 0,
            bi_x_pels_per_meter: 0,
            bi_y_pels_per_meter: 0,
            bi_clr_used: 0,
            bi_clr_important: 0,
        },
        colors: [0; 3],
    };
    unsafe {
        StretchDIBits(
            hdc,
            0,
            0,
            soft.w as i32,
            soft.h as i32,
            0,
            0,
            soft.w as i32,
            soft.h as i32,
            soft.buf.as_ptr() as *const c_void,
            &bmi,
            0, // DIB_RGB_COLORS
            0x00CC_0020, // SRCCOPY
        );
    }
}

fn clipboard_text(hwnd: HWND) -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 || OpenClipboard(hwnd) == 0 {
            return None;
        }
        let h = GetClipboardData(CF_UNICODETEXT);
        let mut out = None;
        if !h.is_null() {
            let p = GlobalLock(h) as *const u16;
            if !p.is_null() {
                let mut len = 0usize;
                while *p.add(len) != 0 {
                    len += 1;
                }
                let slice = std::slice::from_raw_parts(p, len);
                out = Some(String::from_utf16_lossy(slice));
                GlobalUnlock(h);
            }
        }
        CloseClipboard();
        out
    }
}

fn map_key(vk: i32) -> Option<egui::Key> {
    use egui::Key::*;
    Some(match vk {
        0x0D => Enter,
        0x1B => Escape,
        0x08 => Backspace,
        0x09 => Tab,
        0x2E => Delete,
        0x25 => ArrowLeft,
        0x26 => ArrowUp,
        0x27 => ArrowRight,
        0x28 => ArrowDown,
        0x24 => Home,
        0x23 => End,
        0x21 => PageUp,
        0x22 => PageDown,
        0x20 => Space,
        _ => return None,
    })
}

/// 软件渲染主循环。成功返回 Ok(())（窗口关闭后正常退出）。
pub fn run() -> Result<(), String> {
    unsafe {
        let instance = GetModuleHandleW(null_mut());
        let class_name = wide("VHD1KSoftWnd");
        let wc = WNDCLASSW {
            style: 0x0002 | 0x0020, // CS_HREDRAW | CS_VREDRAW
            lpfn_wnd_proc: Some(wnd_proc),
            cb_cls_extra: 0,
            cb_wnd_extra: 0,
            h_instance: instance,
            h_icon: null_mut(),
            h_cursor: LoadCursorW(null_mut(), IDC_ARROW),
            hbr_background: null_mut(),
            lpsz_menu_name: std::ptr::null(),
            lpsz_class_name: class_name.as_ptr(),
        };
        if RegisterClassW(&wc) == 0 {
            return Err("RegisterClassW 失败".into());
        }
        let title = wide("VHD(X) Tool — 软件渲染");
        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW,
            80,
            60,
            940,
            700,
            null_mut(),
            null_mut(),
            instance,
            null_mut(),
        );
        if hwnd.is_null() {
            return Err("CreateWindowExW 失败".into());
        }

        let mut rc: RECT = std::mem::zeroed();
        GetClientRect(hwnd, &mut rc);
        let (w, h) = (
            (rc.right - rc.left).max(1) as usize,
            (rc.bottom - rc.top).max(1) as usize,
        );
        VW.store(w as u32, std::sync::atomic::Ordering::SeqCst);
        VH.store(h as u32, std::sync::atomic::Ordering::SeqCst);
        let _ = SOFT.set(std::sync::Mutex::new(Soft::new(w, h)));

        let ctx = egui::Context::default();
        ctx.set_pixels_per_point(1.0);
        let app = crate::App::new_with_ctx(&ctx);
        UI.with(|cell| {
            *cell.borrow_mut() = Some(Ui { ctx, app });
        });

        RUNNING.store(true, std::sync::atomic::Ordering::SeqCst);
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);

        let mut msg: MSG = std::mem::zeroed();
        loop {
            while PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) != 0 {
                if msg.message == WM_QUIT {
                    // 第三方对话框收尾会塞 WM_QUIT，不是我们要退出
                    continue;
                }
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
            if !RUNNING.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(());
            }

            if DIRTY.swap(false, std::sync::atomic::Ordering::SeqCst) {
                frame(hwnd);
                continue;
            }
            if GetMessageW(&mut msg, null_mut(), 0, 0) == 0 {
                // 只在取到 WM_QUIT 时返回 0，同样不能当成退出
                if !RUNNING.load(std::sync::atomic::Ordering::SeqCst) {
                    return Ok(());
                }
                continue;
            }
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

fn frame(hwnd: HWND) {
    let t0 = std::time::Instant::now();
    let vw = VW.load(std::sync::atomic::Ordering::SeqCst) as usize;
    let vh = VH.load(std::sync::atomic::Ordering::SeqCst) as usize;
    let events = EVENTS
        .lock()
        .map(|mut q| std::mem::take(&mut *q))
        .unwrap_or_default();
    let modifiers = current_modifiers();
    let focused = FOCUSED.load(std::sync::atomic::Ordering::SeqCst);
    let mut delay = std::time::Duration::from_secs(3600);
    let mut prim_count = 0usize;
    let (mut t_run, mut t_paint, mut t_blit) = (0u128, 0u128, 0u128);

    UI.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(ui) = guard.as_mut() else { return };
        let screen = egui::Rect::from_min_size(
            egui::Pos2::ZERO,
            egui::vec2(vw as f32, vh as f32),
        );
        let raw = egui::RawInput {
            screen_rect: Some(screen),
            modifiers,
            focused,
            events,
            ..Default::default()
        };
        let ctx = ui.ctx.clone();
        let app = &mut ui.app;
        // 注意：ctx.run 里可能弹模态对话框（rfd），这段期间不持任何全局锁
        let t = std::time::Instant::now();
        let out = ctx.run(raw, |ctx| app.draw(ctx));
        t_run = t.elapsed().as_millis();

        if let Some(lock) = SOFT.get() {
            if let Ok(mut soft) = lock.lock() {
                let t = std::time::Instant::now();
                soft.resize(vw, vh);
                soft.apply(&out.textures_delta);
                soft.clear(egui::Color32::from_rgb(0xF7, 0xF8, 0xFA));
                let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
                prim_count = prims.len();
                soft.paint(&prims);
                t_paint = t.elapsed().as_millis();
                let t = std::time::Instant::now();
                let hdc = unsafe { GetDC(hwnd) };
                if !hdc.is_null() {
                    blit(hdc, &soft);
                    unsafe { ReleaseDC(hwnd, hdc) };
                }
                t_blit = t.elapsed().as_millis();
            }
        }

        // repaint 调度：egui 要动画（转圈）就装定时器，否则等消息
        delay = out
            .viewport_output
            .values()
            .next()
            .map_or(delay, |v| v.repaint_delay);
    });

    // 一帧到底花了多久：慢的时候别再按 60fps 排动画，否则重绘把输入事件压在后面，
    // 点一下要等好几帧。设了 VHD1K_FRAME_TRACE 就把每帧拆成界面/光栅/贴屏三段记账。
    let ms = t0.elapsed().as_millis().min(5000) as u32;
    LAST_FRAME_MS.store(ms, std::sync::atomic::Ordering::SeqCst);
    if frame_trace() {
        crate::log_line(&format!(
            "[帧] {ms}ms = 界面 {t_run} / 光栅 {t_paint} / 贴屏 {t_blit}，图元 {prim_count}"
        ));
    }

    let mut wait_ms = delay.as_millis().max(16) as u32;
    if ms >= 40 {
        wait_ms = wait_ms.max(ms);
    }
    unsafe {
        if delay < std::time::Duration::from_millis(500) {
            SetTimer(hwnd, 1, wait_ms.min(1000), null_mut());
        } else {
            KillTimer(hwnd, 1);
        }
    }
}