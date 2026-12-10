# Aurora Programming Language

```
      /\                                
     /  \  _   _ _ __ ___  _ __ __ _ 
    / /\ \| | | | '__/ _ \| '__/ _` |
   / ____ \ |_| | | | (_) | | | (_| |
  /_/    \_\__,_|_|  \___/|_|  \__,_|
```

> **Aurora**: Yüksek seviyeli zarafet, sistem seviyesinde performans ve mutlak kontrol.
> *"High-level ergonomics, low-level power."*

---

## Genel Bakış

Aurora; modern, okunabilir ve ekspresif bir söz dizimini C/Rust düzeyinde sıfır maliyetli soyutlamalar (zero-cost abstractions) ve donanım kontrolüyle birleştiren yeni nesil bir sistem ve genel amaçlı programlama dilidir.

### Temel Özellikler
* **Zarif Söz Dizimi**: Python ve Swift benzeri temiz, okunabilir, minimum noktalama işareti gerektiren modern syntax.
* **Tavizsiz Performans**: Rust ile geliştirilmiş, gereksiz heap tahsislerinden arındırılmış yüksek performanslı derleyici ve sanal makine.
* **Çift Modlu Bellek Mimarisi**:
  * *High-level Safe*: GC duraksaması olmadan otomatik güvenli bellek (RAII & Statik Yaşam Süresi).
  * *Low-level System*: Doğrudan ham işaretçiler (`*const T`, `*mut T`), manuel tahsis ve C FFI.
* **Gelişmiş Tip Sistemi**: Güçlü statik tipleme, yerel tip çıkarımı, jenerikler (`struct Box<T>`, `fn id<T>(x: T)`), trait'ler ve dinamik trait dispatch'i (`impl Trait for Type`), null güvenliği (`Option<T>`), pattern matching.
* **Kapsamlı Standart Kütüphane**: `math`, `str`, `array`, `map`, `set`, `io`, `time`, `channel`, `ptr`, `bit` ve `cpu` modülleri (`math::sqrt`, `str::upper`, `map::set`, `channel::send`).
* **Düşük Seviyeli Sistem Erişimi**: `unsafe` blokları, ham işaretçiler (`*const T`, `*mut T`), `alloc`/`free`/`realloc`, `extern "C"` ile C ABI FFI, ve bit düzeyinde işlemler (`bit::count_ones`, `bit::rotl`).
* **Native AOT (LLVM)**: Aurora IR'yi LLVM IR'ye indirgeyip `clang` ile platforma özgü makine kodu üretir (`aurora aot`). `-O0..-O3`, `--lto` ve `--target <triple>` desteklenir. AOT backend'i çekirdek dil, sayılar, diziler, işaretçiler/FFI ve senkron standart kütüphane alt kümesini kapsar; `map`, `set` ve `channel` gibi dinamik yapılar VM üzerinde çalışmaya devam eder.

---

## Proje Mimarisi (Workspace Crates)

* `crates/aurora-ast`: Soyut Söz Dizimi Ağacı (AST) düğümleri ve kaynak kod konumlandırma (`Span`).
* `crates/aurora-lexer`: Sıfır kopyalı (zero-copy), UTF-8 destekli tokenizasyon motoru.
* `crates/aurora-parser`: Pratt algoritması tabanlı öncelik denetimli söz dizimi ayrıştırıcısı.
* `crates/aurora-sema`: Semantik analiz, tip çıkarımı ve hiyerarşik sembol tablosu.
* `crates/aurora-vm`: Komut kümesi (Bytecode OpCodes), yüksek performanslı sanal makine, standart kütüphane (`stdlib`) ve C ABI/FFI katmanı (`ffi`).
* `crates/aurora-codegen`: Aurora IR'den LLVM IR üreten native AOT backend'i ve C ABI runtime'ı.
* `crates/aurora-cli`: `aurora` komut satırı arayüzü (`run`, `build`, `aot`, `check`, `repl`, `fmt`).

---

## Kurulum ve Çalıştırma

Projeyi derlemek ve testleri çalıştırmak için Rust ortamı gereklidir.

```bash
# Projeyi derleme
cargo build --workspace

# Testleri çalıştırma
cargo test --workspace

# Clippy linter denetimi
cargo clippy --workspace

# CLI uygulamasını çalıştırma
cargo run -p aurora-cli -- --help

# LLVM tabanlı native derleme (clang gerekir)
cargo run -p aurora-cli -- aot examples/fibonacci.au -O 3 --lto

# Üretilen LLVM IR'yi de sakla
cargo run -p aurora-cli -- aot examples/fibonacci.au --emit-llvm
```

---

## Yol Haritası ve Kurallar

* Detaylı aşamalar ve fazlar için: [`ROADMAP.md`](ROADMAP.md)
* Geliştirme ilkeleri ve yapay zeka standartları için: [`AI_RULES.md`](AI_RULES.md)

