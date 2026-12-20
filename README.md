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
  * *Low-level System*: Doğrudan ham işaretçiler (`Ptr<T>`, `MutPtr<T>`), `raw { }` blokları, manuel tahsis ve C FFI.
* **Gelişmiş Tip Sistemi**: Güçlü statik tipleme, yerel tip çıkarımı, jenerikler (`struct Box<T>`, `def id<T>(value: T) -> T`), `protocol`'ler ve dinamik dispatch (`extend Type: Protocol`), null güvenliği (`T?`), pattern matching.
* **Kapsamlı Standart Kütüphane**: `math`, `str`, `array`, `map`, `set`, `io`, `time`, `channel`, `ptr`, `bit` ve `cpu` modülleri (`math.sqrt`, `str.upper`, `map.set`, `channel.send`).
* **Düşük Seviyeli Sistem Erişimi**: `raw { }` blokları, ham işaretçiler (`Ptr<T>`, `MutPtr<T>`), `mem.alloc`/`mem.free`, `extern "C"` ile C ABI FFI ve bit düzeyinde işlemler (`bit.count_ones`, `bit.rotl`).
* **Native AOT (x86-64)**: `aurora aot` varsayılan olarak tipli MIR'i doğrudan tüketen kendi x86-64 backend'ini kullanır; instruction selection, x86-64 encoding ve Windows COFF object üretimi backend içindedir, yalnızca paylaşılan C runtime derlemesi ve linkleme sistem araç zincirine (`clang`, `gcc`/`cc`, `lld-link`/`link`; `AURORA_CC`/`AURORA_LINKER`) bırakılır. Çekirdek dil, sayılar, aggregate'ler, closure/protokol dispatch'i, bellek/işaretçiler ve senkron standart kütüphane alt kümesi desteklenir. LLVM tabanlı bytecode ve MIR→LLVM yolları `--backend bytecode` / `--backend mir` ile opt-in kalır.

---

## Hızlı Söz Dizimi (v2)

```au
// Tek dilbilgisi, iki güç seviyesi.
struct Point {
    x: i64
    y: i64
}

extend Point {
    def sum(self) -> i64 {
        self.x + self.y
    }
}

def main() {
    let p = Point(x: 3, y: 4)
    var total = p.sum()
    total += 1
    println(total)

    let buffer = mem.alloc::<i64>(4)
    raw {
        buffer[0] = 42
        println(buffer[0])
        mem.free(buffer)
    }
}
```

Kurallar: satır sonu ifade sonudur (`;` yok), `let` immutable / `var` mutable,
`ref place` adres alır, `p[0]` pointer dereference'ıdır. Tam sözleşme için
[`docs/syntax-v2.md`](docs/syntax-v2.md), biçim için [`docs/style.md`](docs/style.md).

Eski `fn` / `let mut` / `trait` / `impl` / `unsafe` / `*mut T` sözdizimi 0.2'de
kaldırılmıştır. Mevcut dosyaları taşımak için:

```bash
aurora migrate src/          # yerinde yeniden yaz
aurora migrate --check src/  # yalnızca raporla
```

---

## Proje Mimarisi (Workspace Crates)

* `crates/aurora-ast`: Soyut Söz Dizimi Ağacı (AST) düğümleri ve kaynak kod konumlandırma (`Span`).
* `crates/aurora-lexer`: Sıfır kopyalı (zero-copy), UTF-8 destekli tokenizasyon motoru.
* `crates/aurora-parser`: Pratt algoritması tabanlı öncelik denetimli söz dizimi ayrıştırıcısı.
* `crates/aurora-sema`: Semantik analiz, tip çıkarımı ve hiyerarşik sembol tablosu.
* `crates/aurora-mir`: Tipli ara temsil (MIR): basic block CFG, tipli local'ler, aggregate kurulumu, doğrulayıcı ve metin yazıcı. AST→MIR indirgemesi P1 kapsamında çekirdek dili kapsar.
* `crates/aurora-vm`: Komut kümesi (Bytecode OpCodes), yüksek performanslı sanal makine, standart kütüphane (`stdlib`) ve C ABI/FFI katmanı (`ffi`).
* `crates/aurora-codegen`: Aurora IR'den LLVM IR üreten native AOT backend'i ve C ABI runtime'ı.
* `crates/aurora-x64`: Tipli MIR'i doğrudan x86-64 makine koduna indirgeyen backend; kendi instruction encoder'ı ve Windows x64 COFF object yazıcısıyla çalışır.
* `crates/aurora-cli`: `aurora` komut satırı arayüzü (`run`, `build`, `aot`, `mir`, `check`, `fmt`, `migrate`, `repl`) ve `--json` çıktı modu.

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

# Sözdizimi ve tip denetimi (makine okunabilir JSON ile)
cargo run -p aurora-cli -- check --json examples/fibonacci.au

# Tipli MIR'i indirge ve doğrula
cargo run -p aurora-cli -- mir examples/fibonacci.au

# Biçimlendirme ve biçim denetimi
cargo run -p aurora-cli -- fmt examples/fibonacci.au
cargo run -p aurora-cli -- fmt --check --json examples/fibonacci.au

# Eski (0.1) kaynakları v2'ye taşıma
cargo run -p aurora-cli -- migrate --check examples/
cargo run -p aurora-cli -- migrate examples/

# Varsayılan native AOT: tipli MIR'den x86-64
cargo run -p aurora-cli -- aot examples/fibonacci.au -o fib

# Üretilen x86-64 assembly'ini de sakla
cargo run -p aurora-cli -- aot examples/fibonacci.au --emit-asm -o fib

# LLVM tabanlı bytecode backend'i (opt-in, clang gerekir)
cargo run -p aurora-cli -- aot examples/fibonacci.au --backend bytecode -O 3 --lto -o fib-llvm

# Tipli MIR → LLVM backend'i (opt-in)
cargo run -p aurora-cli -- aot examples/fibonacci.au --backend mir -o fib-mir

# Üretilen LLVM IR'yi de sakla (bytecode backend'i)
cargo run -p aurora-cli -- aot examples/fibonacci.au --backend bytecode --emit-llvm
```

---

## Yol Haritası ve Kurallar

* Detaylı aşamalar ve fazlar için: [`ROADMAP.md`](ROADMAP.md)
* Tipli MIR modeli ve P1 backend hattı için: [`docs/mir.md`](docs/mir.md)
* Geliştirme ilkeleri ve yapay zeka standartları için: [`AI_RULES.md`](AI_RULES.md)

