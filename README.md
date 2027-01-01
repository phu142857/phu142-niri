# phu142-niri

Fork của [niri](https://github.com/niri-wm/niri) — compositor Wayland scrollable-tiling — với thêm **Stage Manager** (kiểu macOS Stage Manager).

- **Fork này:** [https://github.com/phu142857/phu142-niri](https://github.com/phu142857/phu142-niri)
- **Niri gốc:** [https://github.com/niri-wm/niri](https://github.com/niri-wm/niri)
- **Tài liệu niri gốc:** [https://niri-wm.github.io/niri/](https://niri-wm.github.io/niri/)

Mọi tính năng của niri gốc vẫn giữ nguyên. Phần dưới chỉ mô tả thêm Stage Manager, cách backup, cài đặt và cấu hình cho fork này.

---

## Stage Manager là gì?

Stage Manager chia màn hình thành hai vùng:


| Vùng             | Mô tả                                                                     |
| ---------------- | ------------------------------------------------------------------------- |
| **Main (stage)** | Ứng dụng chính; kích thước theo `proportion-*` và `main-margin-*` |
| **Cast strip**   | Các app khác hiển thị thumbnail trên cạnh màn hình (`stack-position`); click để đưa lên main      |


---

## Backup trước khi cài

Trước khi thay binary niri, nên sao lưu binary cũ và config:

```bash
# Tạo thư mục backup (có thể đổi ngày tùy ý)
mkdir -p ~/niri-backup-$(date +%Y%m%d)

# Backup binary niri đang dùng (đường dẫn phổ biến)
sudo cp -a "$(command -v niri)" ~/niri-backup-$(date +%Y%m%d)/niri 2>/dev/null \
  || echo "Không tìm thấy niri trong PATH"

# Backup config
cp -a ~/.config/niri ~/niri-backup-$(date +%Y%m%d)/config-niri

# (Tuỳ chọn) Backup session / unit systemd user
cp -a ~/.config/systemd/user/niri.service ~/niri-backup-$(date +%Y%m%d)/ 2>/dev/null || true
```

**Khôi phục niri gốc sau này:**

```bash
sudo install -m 755 ~/niri-backup-YYYYMMDD/niri /usr/local/bin/niri
# hoặc copy lại vào đúng path package manager đã cài (vd. /usr/bin/niri)
cp -a ~/niri-backup-YYYYMMDD/config-niri ~/.config/niri
```

---

## Cài đặt

### Yêu cầu build

- Rust ≥ 1.88 (`rustup` khuyến nghị)
- Thư viện hệ thống giống [hướng dẫn build niri gốc](https://niri-wm.github.io/niri/Getting-Started.html#building)

**Arch / CachyOS** (ví dụ):

```bash
sudo pacman -S --needed base-devel clang systemd-libs libgbm libxkbcommon \
  mesa libwayland libinput dbus seatd pipewire pango libdisplay-info
```

Tên package có thể khác một chút giữa các distro; xem mục Building trong wiki niri gốc nếu `cargo build` báo thiếu thư viện.

[How to test a Wayland compositor?](https://youtu.be/w44fYK5z418?list=PLK4NE4dSsLlw) · *October 2026*

My talk about some testing techniques used in niri: property-based tests, snapshot tests, client-server tests.
The first half overlaps with my RustCon talk, the second half is new.
The talk is in Russian, but I prepared full English subtitles that you can find in YouTube's subtitle language selector.

## Build fork này

### Build và cài binary

```bash
git clone https://github.com/phu142857/phu142-niri.git
cd phu142-niri
cargo build --release
sudo install -m 755 target/release/niri /usr/local/bin/niri
```

Kiểm tra:

```bash
niri --version
which niri
```

### Chạy session

Giống niri gốc:

- Từ display manager: chọn **Niri** khi đăng nhập.
- Từ TTY: `niri-session` hoặc `niri --session`.

Fork **không** thay thế toàn bộ desktop environment — vẫn cần bar, launcher, portal, v.v. như khi dùng niri gốc.

---

## Cấu hình Stage Manager

Config niri nằm tại `~/.config/niri/config.kdl` (định dạng [KDL](https://kdl.dev)).

### Bật Stage Manager

Thêm block `stage-manager` trong `layout { }`:

```kdl
layout {
    center-focused-column "never"

    stage-manager {
        proportion-horizontal 0.825
        proportion-vertical 0.92
        stack-position "left"
        max-cast-groups 2
        thumb-scale 0.19

        auto-use-as-main true
        auto-use-as-main-delay-ms 0

        auto-hide-stack true
        auto-hide-reveal-delay-ms 2000
        auto-hide-dismiss-delay-ms 1000
        auto-hide-edge-width 4
        auto-hide-center-main true
    }
}
```

| Tuỳ chọn | Giá trị ví dụ | Ý nghĩa |
| -------- | ------------- | ------- |
| `proportion-horizontal` | `0.825` | Phần chiều rộng dành cho main, sau khi trừ margin và khe; stack lấy phần còn lại |
| `proportion-vertical` | `0.92` | Chiều cao **tối đa** của main và stack, theo chiều cao màn hình. Đặt `1.0` để chỉ margin quyết định |
| `stack-main-gap` | `2` | Khe giữa stack và main |
| `stack-margin-left/right/top/bottom` | `4` | Khoảng cách từ stack tới mép màn hình |
| `main-margin-left/right/top/bottom` | `4` | Khoảng cách từ main tới mép màn hình |
| `stack-position` | `"left"` | Cast strip bên trái (`right`, `top`, `bottom`) |
| `max-cast-groups` | `2` | Tối đa 2 thumbnail trên strip (mặc định 6). App dư bị ẩn, vẫn mở được bằng Alt+Tab, và hiện lại khi có chỗ |
| `thumb-scale` | `0.19` | Kích thước thumbnail (0.1 – 0.3) |
| `auto-use-as-main` | `true` | Focus thumbnail (bàn phím) → tự lên main |
| `auto-use-as-main-delay-ms` | `0` | Không chờ; lên main ngay khi focus stack |
| `auto-hide-stack` | `true` | Ẩn cast strip khi không sử dụng |
| `auto-hide-reveal-delay-ms` | `2000` | Giữ chuột ở cạnh màn hình 2 giây để hiện strip |
| `auto-hide-dismiss-delay-ms` | `1000` | Ẩn strip sau khi chuột rời strip 1 giây |
| `auto-hide-edge-width` | `4` | Độ rộng vùng kích hoạt sát cạnh, tính bằng logical pixel |
| `auto-hide-center-main` | `true` | Khi strip ẩn, căn giữa main và giữ nguyên kích thước. `false`: main chiếm luôn chỗ của strip |

Với stack `top`/`bottom` thì vai trò của hai `proportion-*` đổi cho nhau. Margin ở cạnh chung của stack và main không dùng đến; cạnh đó chỉ theo `stack-main-gap`.

Kích thước và vị trí chỉ được nhớ khi bạn tự chỉnh; cửa sổ chưa chỉnh luôn theo config. `Mod+C` (`stage-manager-reset-main-layout`) xóa phần đã nhớ.

`proportion` (cũ) vẫn dùng được — gán cả ngang và dọc cùng một giá trị nếu không ghi riêng.

Nếu **không** có block `stage-manager`, compositor chạy layout niri gốc (không có cast strip).

### Phím tắt Stage Manager

Thêm vào `binds { }` (đã có sẵn trong `resources/default-config.kdl`):

```kdl
binds {
    // Cần bật layout.stage-manager ở trên
    Mod+G { stage-manager-toggle-main; }
    Mod+Shift+G { stage-manager-promote-parallel; }
}
```


| Phím          | Tác dụng                                                      |
| ------------- | ------------------------------------------------------------- |
| `Mod+G`       | Đưa app đang chọn trên stack lên main; nếu đang ở main thì đổi chỗ với app gần nhất trong stack |
| `Mod+Shift+G` | Đưa app từ stack lên main song song (tối đa 2 app trên main)  |


`Mod` mặc định là phím **Super** (Windows) khi chạy trên TTY.

### Cửa sổ mới

Cửa sổ mới mở lên main và nhận focus. Cửa sổ có `open-focused false`, hoặc mở khi đang fullscreen, vào stack.

### Tương tác chuột

- **Click thumbnail** trên cast strip → app đó lên main, thay app main hiện tại.
- **Kéo thumbnail** lên vùng main → cùng hiệu ứng thay thế / merge tùy vị trí thả.
- **`auto-use-as-main true`**: focus thumbnail trên stack (bàn phím) → app tự lên main sau `auto-use-as-main-delay-ms` (`0` = ngay lập tức). Giữ kích thước đã resize thủ công. Hover chuột không kích hoạt.
- **`auto-hide-stack true`**: giữ chuột ở cạnh `stack-position` đủ thời gian hoặc nhấn phím điều hướng về phía cạnh đó để hiện stack. Chọn main hoặc rời stack đủ lâu sẽ ẩn lại.

Config reload live: sửa `config.kdl` và lưu — niri tự nạp lại (trừ vài thay đổi cần restart session).

---

## Cửa sổ trong suốt nhưng chữ không mờ

`opacity` của niri làm mờ cả chữ. Thêm `opacity-background-only` để chỉ phần nền tối trong suốt, còn chữ, nút và hình giữ nguyên độ đậm:

```kdl
window-rule {
    opacity 0.7
    opacity-background-only true

    background-effect {
        blur true
    }
}
```

Nền được nhận ra nhờ độ tối của từng điểm ảnh, nên tuỳ chọn này dành cho ứng dụng có giao diện tối. Cửa sổ nền sáng gần như không trong suốt.

---

## Nhãn để click bằng bàn phím

`Mod+Alt+Space` đặt một nhãn lên mọi thứ trông bấm được trên màn hình đang focus: nút, icon, link, ô nhập, thumbnail của Stage Manager. Mũi tên của nhãn chỉ vào thứ sẽ được click. Gõ nhãn để click.

```kdl
binds {
    Mod+Alt+Space repeat=false { toggle-pointer-hints; }
}
```

| Phím | Tác dụng |
| ---- | -------- |
| Chữ trên nhãn | Click trái. Giữ `Shift` để click phải |
| `Tab` rồi gõ nhãn | Chỉ đưa chuột tới đó và bật con trỏ bàn phím (`toggle-keyboard-pointer`) để kéo hoặc cuộn |
| `Backspace` | Xóa chữ vừa gõ |
| `Esc`, hoặc phím mở | Đóng |

Mục tiêu được đoán từ hình ảnh trên màn hình nên có thể sót một vài nút. Cách nhận diện dựa theo [wl-kbptr](https://github.com/moverest/wl-kbptr), không cần OpenCV.

Các tuỳ chọn, tất cả đều có thể bỏ qua. Nếu `background-color` trong suốt một phần (ví dụ `"#10141699"`), nền nhãn có blur theo block `blur { }` chung:

```kdl
pointer-hints {
    symbols "asdfghjklqwertyuiopzxcvbnm" // chữ dùng làm nhãn, dễ gõ trước
    background-color "#ffd43b"           // nhãn và mũi tên
    border-color "#161200"               // viền quanh nhãn và mũi tên
    text-color "#161200"
}
```

---

## Gỡ / quay lại niri gốc

1. Khôi phục binary từ thư mục backup (mục [Backup](#backup-trước-khi-cài)).
2. Trong `config.kdl`, xóa hoặc comment block `stage-manager { }` và các bind `stage-manager-`* nếu không dùng trên bản gốc.
3. Đăng xuất và đăng nhập lại session.

---

## Phát triển

```bash
cargo build
cargo test -p niri-config stage_manager
```

Stage Manager: `src/layout/stage_manager.rs`, tích hợp workspace tại `src/layout/workspace.rs`.

---

## Giấy phép

Giữ nguyên **GPL-3.0-or-later** như [niri gốc](https://github.com/niri-wm/niri/blob/main/LICENSE).
