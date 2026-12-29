# AGENTS.md — terminal-rs

Port Rust dari `~/project/terminal` (Bun + Svelte). Tujuan, berurutan: **stabil → ringan → lengkap**. Hanya UX yang dibawa; jangan menambah fitur atau lapisan yang tidak diminta UX-nya. Teks UI berbahasa Inggris. Lisensi GPL-3 (elemen terminal diadaptasi dari Zed).

## Arsitektur

- **Satu proses.** Tidak ada server, tidak ada soket, tidak ada mode browser.
- `Store` (entity GPUI, `store.rs`) satu-satunya pemilik SQLite dan semua sesi. UI membaca darinya dan memanggil metodenya; UI tidak pernah membuka basis data sendiri.
- Id sesi == id baris `tab`.
- **Baris sidebar = group, tab = terminal di dalamnya.** `tab.grp_id` menunjuk group-nya; group hilang bersama tab terakhirnya. Tab yang masih terbuka di sebuah group **dihidupkan lagi saat boot** (id, judul, folder sama; shell baru, scrollback tidak ikut) — karena itu `shutdown` tidak menutup baris `tab`.
- Tiga thread per sesi (baca PTY, tulis PTY, tunggu keluar). Flag `dirty` menggabungkan wakeup — `cat` berkas besar tidak boleh menghasilkan satu repaint per chunk.
- Hanya terminal aktif yang ada di pohon elemen; yang lain tetap hidup di `Store` tanpa dilukis.
- **Kunci `Term` jangan dipegang selama melukis.** Salin yang terlihat, lepas kunci, baru lukis.
- Instance tunggal lewat `File::try_lock` di `<store_dir>/lock`. Boot menghapus baris terminal lama, jadi instance kedua akan merusak yang pertama.
- Basis data mulai kosong; tidak pernah menyentuh `terminal.db` milik aplikasi Bun.

## PTY dan riwayat

- Sinyal selain SIGINT dikirim ke **process group** (`-pid`), supaya anak seperti Vite ikut mati. Dijaga tes di `session.rs`.
- Kode keluar diambil dari `wait()` proses anak, bukan dari EOF PTY.
- Riwayat diambil dari kait `preexec` zsh lewat `ZDOTDIR` (`hook.rs`), tidak pernah dari ketikan mentah. `Cmd` dan `Cwd` adalah OSC terpisah; escape kait dibuang dari aliran sebelum sampai ke `Term`.
- Keunikan perintah pakai kolom generated `project_key`, bukan `UNIQUE(project_id, text)` — NULL tidak pernah sama dengan NULL.

## GPUI

- Bootstrap lewat `gpui-kit` (`gpui_kit::application()`, `open_window`). Komponen dari `gpui_kit::component` (gpui-component). Ikon: `icons/<nama-lucide>.svg`.
- Ukuran teks sendiri pakai `fs(px)` (rem), supaya ikut setelan ukuran teks antarmuka.
- Pintasan = action + key binding di konteks `Workspace`. Pintasan angka (⌘1–9, ⌃1–9, ⌘⇧1–9) dibaca di `capture_key_down`.
- **Fokus hilang tanpa galat.** Menutup dialog/menu/popover meninggalkan jendela tanpa fokus, lalu semua pintasan mati. `on_focus_lost` mengembalikannya ke terminal, dan `stray_key` meneruskan ketikan nyasar. Jangan dihapus.
- 16 warna ANSI tetap, tidak ikut tema.
- Shader dikompilasi saat jalan (`runtime_shaders`) karena toolchain Metal tidak terpasang di mesin dev.

## Menjalankan

```bash
cargo run                      # dev
cargo test                     # termasuk tes PTY dengan zsh sungguhan
cargo build --release
```

## Rilis dan auto-update

```bash
./restart.sh                                         # dev: bundle ad-hoc, tutup app, buka yang baru
NOTARY_PROFILE=figma-lite-notary scripts/release.sh  # rilis versi di Cargo.toml
```

- Rilis = naikkan `version` di `Cargo.toml`, commit, jalankan `scripts/release.sh`. Ia membangun universal, menandatangani dengan Developer ID, notarisasi, lalu membuat GitHub Release `v<versi>`.
- `src/update.rs` memeriksa rilis terbaru saat boot dan tiap 6 jam, mengunduh, lalu **memasangnya saat app keluar** — tidak pernah saat berjalan, karena restart mematikan semua shell.
- **Unduhan hanya dipercaya kalau Team ID tanda tangannya sama** (`TEAM` di `update.rs`). Jangan dilonggarkan: itu satu-satunya yang mencegah unduhan yang dibelokkan ikut dijalankan.
- Bundle dev (ad-hoc, tanpa Team ID) tidak pernah meng-update dirinya — kalau tidak, hasil `./restart.sh` akan ditimpa rilis.
- Nama aset `…-macos-universal.zip` dipakai di `release.sh` dan `update.rs`; ubah keduanya atau jangan sama sekali.

`TERMINAL_RS_HOME=/tmp/x` memindahkan basis data dan kunci — pakai itu untuk setiap run percobaan.

## Menguji UI tanpa mencuri fokus

Jangan membuka jendela percobaan di depan pengguna. Pakai driver gpui-kit (jendela di latar, dikendalikan lewat stdin):

```bash
cargo build --features driver
printf 'wait 2000\ntype ls\nkey enter\nwait 500\nscreenshot /tmp/a.png\nquit\n' > /tmp/s.txt
GPUI_KIT_DRIVER=stdin GPUI_KIT_DRIVER_SIZE=1200x780 TERMINAL_RS_HOME=/tmp/trs-dev \
  ./target/debug/terminal-rs < /tmp/s.txt
```

Perintah: `wait ms`, `type teks`, `key secondary-t` / `key ctrl-1` / `key escape`, `click x y` (px logis), `click x y right`, `click x y count=2`, `click label:"Add project"` (hanya elemen komponen yang punya label), `drag x1 y1 x2 y2`, `screenshot path`, `quit`.

Tulis tes untuk logika yang gagalnya tanpa suara (parser, upsert riwayat, pemetaan tombol, `split_path`). Jangan menulis tes untuk gaya tampilan.
