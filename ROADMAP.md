# Aurora Programming Language - Master Roadmap

> **Aurora**: Yüksek seviyeli zarafet, sistem seviyesinde performans ve mutlak kontrol.
> *"High-level ergonomics, low-level power."*

---

## 1. Vizyon ve Felsefe

Aurora, modern yazılım geliştiricilerinin iki ayrı dünya arasında (hızlı prototipleme sağlayan yüksek seviyeli diller ile donanımı doğrudan kontrol eden sistem dilleri) seçim yapmak zorunda kalmasını ortadan kaldırmayı hedefler.

* **Söz Dizimi Zarafeti**: Python, Swift ve Rust'ın en temiz yanlarını birleştiren, minimum söz dizimsel gürültüye (noise) sahip, okunabilir ve hızlı yazılabilen modern syntax.
* **Tavizsiz Performans**: Sıfır maliyetli soyutlamalar (zero-cost abstractions), agresif optimizasyonlar ve C/Rust seviyesinde çalışma hızı.
* **Çift Modlu Bellek Yönetimi**:
  * **Güvenli Mod (Safe/High-Level)**: Otomatik yaşam döngüsü (RAII + Akıllı Referans/Region/Ownership analizi), çöp toplayıcı (GC) duraksamaları olmadan tam bellek güvenliği.
  * **Sistem Modu (Low-Level/Unsafe)**: Doğrudan işaretçi (raw pointer) manipülasyonu, özel bellek tahsis ediciler (custom allocators), satır içi (inline) assembly ve donanım kayıtlarına doğrudan erişim.
* **Modern Tip Sistemi**: Statik, güçlü ve tip çıkarımına (type inference) sahip. Null güvenliği (`T?` / `Option<T>`), cebirsel veri tipleri (enums/variants), pattern matching ve trait/interface tabanlı kompozisyon.

---

## 2. Geliştirme Yol Haritası (Phased Roadmap)

```
[Faz 1: Temeller & Altyapı] ──▶ [Faz 2: Lexer & Tokenizer] ──▶ [Faz 3: AST & Parser]
          │                                                               │
          ▼                                                               ▼
[Faz 6: CLI & Test Suite]  ◀── [Faz 5: Bytecode VM / JIT]  ◀── [Faz 4: Semantik Analiz & Tipler]
          │
          ▼
[Faz 7: Standart Kütüphane] ──▶ [Faz 8: Low-Level Bellek & FFI] ──▶ [Faz 9: LLVM / Native Backend]
```

### Faz 1: Çalışma Alanı, Mimari Tasarım ve Geliştirme Araçları
- [x] Rust Workspace mimarisinin kurulması (`aurora-lexer`, `aurora-parser`, `aurora-ast`, `aurora-sema`, `aurora-vm`, `aurora-cli`).
- [x] Linter, formatlayıcı ve test altyapısının konfigürasyonu (`rustfmt.toml`, Clippy kuralları).
- [x] Detaylı Roadmap ve AI kurallarının oluşturulması (`ROADMAP.md`, `AI_RULES.md`, `.cursorrules`).
- [x] Git sürüm kontrolünün başlatılması ve ilk commit/push yapısının hazırlanması.

### Faz 2: Lexer & Kaynak Yönetimi (Tokenization)
- [x] UTF-8 destekli, sıfır kopyalı (zero-copy) Lexer tasarımı.
- [x] Detaylı kaynak konumu takibi (`Span`, `SourceLocation`, `SourceMap`).
- [x] Anahtar kelimeler, tanımlayıcılar (identifiers), sayılar (hex, bin, octal, float, integer with type suffixes), karakter ve ham dizeler (raw strings), operatörler.
- [x] Renkli ve açıklayıcı söz dizimi hata raporlama motoru (diagnostics with labels & hints, source snippets).

### Faz 3: AST & Pratt Parser
- [x] Zengin Soyut Söz Dizimi Ağacı (AST) tanımları.
- [x] Pratt Parsing algoritması ile öncelik tabanlı (precedence) ikili/tekli operatör çözümleme.
- [x] İfadeler (Expressions): Değişken atamaları, fonksiyon çağrıları, lambda ifadeleri, match blokları, if-else, döngüler (`while`, `for`, `loop`), pipeline (`|>`), dizi indeksleme, üye erişimi, aralıklar.
- [x] Tanımlamalar (Declarations): `def`, `let`, `var`, `const`, `struct`, `enum`, `protocol`, `extend`, `type`, `use`, `raw`.
- [x] Hata kurtarma (Error recovery): Parser'ın ilk hatada durmayıp sonraki hataları da tespit edebilmesi (`synchronize`).

### Faz 4: Semantik Analiz & Tip Sistemi (Sema)
- [x] Kapsam ve Sembol Tablosu (Scope & Symbol Table) hiyerarşisi.
- [x] Tip Çıkarımı (Local Type Inference - Hindley-Milner / Bidirectional type checking).
- [x] Statik Tip Denetimi: İlkel tipler (`i8..i128`, `u8..u128`, `f32`, `f64`, `bool`, `string`), bileşik tipler, jenerikler (Generics).
- [x] Null Güvenliği: `Option<T>` / `T?` ve unwrap kuralları.
- [x] Değişkenlik (Mutability) ve yaşam süresi/sahiplik kurallarının doğrulanması.

### Faz 5: Ara Kod (IR) ve Bytecode VM / JIT Motoru
- [x] Optimize edilebilir Aurora IR (Yığın veya Kayıt tabanlı Bytecode).
- [x] Hızlı Yürütme Sanal Makinesi (Aurora VM):
  - Komut kümesi (OpCodes): Aritmetik, mantıksal, bellek yükleme/saklama, atlama (jumps), çağrı yığını (call stack).
  - Değer temsili (Tagged Unions veya NaN-boxing ile minimum bellek ayak izi).
- [x] Performans profilleme ve mikro benchmark altyapısı (Criterion).

### Faz 6: Aurora CLI & Geliştirici Deneyimi (DX)
- [x] `aurora run <file.au>`: Hızlı çalıştırma modu.
- [x] `aurora build <file.au>`: Derleme modu.
- [x] `aurora repl`: İnteraktif kabuk (Read-Eval-Print Loop).
- [x] `aurora check`: Hızlı söz dizimi ve tip denetimi (kod çalıştırmadan).
- [x] `aurora fmt`: Kod biçimlendirici.
- [x] Kapsamlı entegrasyon test takımı ve örnek Aurora programları (`examples/`).

### Faz 7: Standart Kütüphane (Aurora Core / Stdlib)
- [x] Giriş/Çıkış (I/O, dosya işlemleri, konsol renklendirme).
- [x] Temel veri yapıları: Dinamik Diziler (`Array<T>`), Hash Tabloları (`Map<K, V>`), Kümeler (`Set<T>`).
- [x] Matematik ve dize (string) manipülasyon yardımcıları.
- [x] Eşzamanlılık ve Kanallar (Channels, async/await temelleri).

### Faz 8: Düşük Seviyeli Sistem Yetenekleri & FFI
- [x] `raw { }` blokları ve doğrudan bellek işaretçileri (`Ptr<T>`, `MutPtr<T>`).
- [x] Manuel bellek yönetimi API'leri (`mem.alloc`, `mem.free`, `mem.copy`, `mem.fill`).
- [x] C ABI Uyumluluğu: `extern "C"` bildirimleri ve host C-ABI fonksiyonları (`malloc`, `memcpy`, `strlen`, ...).
- [x] Bit düzeyinde manipülasyon ve donanım kontrol yetenekleri.

### Faz 9: LLVM / Cranelift ile Native AOT Derleme
- [x] Aurora IR -> LLVM IR çevirici (`aurora-codegen`, `aurora aot`).
- [x] Platforma özgü optimize edilmiş makine kodu (ELF, PE/COFF, Mach-O) üretimi (`clang` ve `--target <triple>` ile).
- [x] LTO (Link-Time Optimization) ve agresif optimizasyon bayrakları (`--lto`, `-O0..-O3`).

### Faz 10: Syntax v2 ve Araç Zinciri
- [x] Tek dilbilgisi / iki güç seviyesi sözleşmesi (`docs/syntax-v2.md`, `docs/grammar.ebnf`, `docs/style.md`, `docs/ai-guide.md`).
- [x] `def`, `let`/`var`, `protocol`/`extend`, `raw { }`, `Ptr<T>`/`MutPtr<T>`, `ref`, `p[i]`, dot-path ve satır sonu tabanlı sözdizimi.
- [x] Token tabanlı `aurora fmt`, `check --json` ve `fmt --check --json`.
- [x] `aurora migrate` ile eski kaynakları v2'ye taşıma.
- [x] Golden test harness (`tests/golden`) ve örneklerin v2'ye geçirilmesi.

---

## 3. Örnek Aurora Söz Dizimi Önizlemesi

```aurora
// Yüksek Seviyeli Zarafet (High-Level Elegance)
struct User {
    id: u64
    name: string
    email: string?
}

def calculate_scores(numbers: [i32]) -> i32 {
    numbers
        |> filter(|x| x > 0)
        |> map(|x| x * 2)
        |> sum()
}

// Düşük Seviyeli Güç & Performans (Low-Level Control)
def fast_memory_copy(dest: MutPtr<u8>, src: Ptr<u8>, count: usize) {
    raw {
        var i: usize = 0
        while i < count {
            dest[i] = src[i]
            i += 1
        }
    }
}

def main() {
    let message = "Merhaba Aurora!"
    println(message)

    let scores = [10, -5, 20, 30]
    let total = calculate_scores(scores)
    println("Toplam:", total)
}
```

---

## 4. Backend Hattı: P1 — Tipli MIR

A0–A6 sözdizimi çalışması tamamlandı. Backend çalışması, iki yolun (VM ve
native) aynı tipli temsili paylaşması için MIR ile başlar.

### P1.1 MIR çekirdeği
- [x] `aurora-mir` crate'i: tipli local'ler, basic block CFG, açık
  terminator'lar ve `Place` / `Operand` / `Rvalue` modeli.
- [x] `MirType` çözümlemesi: primitives, pointer, optional, array, tuple,
  range, struct ve enum.
- [x] Metinsel MIR yazıcısı (`print_module`, `print_function`).
- [x] Yapısal/tip doğrulayıcı (`verify_module`).
- [x] `aurora mir <file.au>` CLI komutu ve entegrasyon testi.

### P1.2 AST → MIR indirgemesi
- [x] Fonksiyonlar, `let`/`var`/`const`, blok kapsamı ve erken `return`.
- [x] Aritmetik, karşılaştırma, bit işlemleri, kısa devreli mantık.
- [x] `if`/`else`, `while`, range tabanlı `for`, `loop`,
  `break`/`continue`.
- [x] Fonksiyon/metot/modül çağrıları.
- [x] Struct, enum, tuple, array, range aggregate'leri ve `ref`.
- [x] `match`: literal/wildcard/varyant desenleri, guard'lar ve binding'ler.
- [x] Lambda/closure indirgemesi ve fonksiyon değerleri.
- [x] Dizi iterasyonu ve destructuring.

### P1.3 MIR → LLVM
- [x] Skaler MIR→LLVM IR indirgemesi (iN, f32/f64, bool, char, string,
  pointer); `%av` yalnızca runtime sınırında.
- [x] `aurora aot --backend mir` opt-in yolu; varsayılan hâlâ bytecode
  (P2.6 itibarıyla varsayılan x86-64 backend'i).
- [x] VM ile native arasında diferansiyel testler (fibonacci, temel
  kontrol akışı, string dönüşleri).
- [x] Struct/tuple/array layout, aggregate construction ve alan/indeks
  projeksiyonları.
- [x] Enum layout (`{ i32, [N x i64] }`), varyant construction ve `match`
  lowering.
- [x] `extend` metot çağrıları, `mem.alloc::<T>` / `mem.free` ve ham pointer
  indeksleme.
- [x] `ref` / adres-alma ve `cpu`/`bit`/`ptr` intrinsic dönüş tipleri.
- [x] Boyutsuz `[T]` dinamik array'leri: literal, `push`, `len`, `sum` ve
  `arr[i]` okuma/yazma.
- [x] Generic fonksiyon monomorfizasyonu (açık/kapalı tip argümanı, manglama).
- [x] Generic struct ve generic `extend` metot monomorfizasyonu.
- [x] Generic enum monomorfizasyonu ve generic enum desenleri.
- [x] Protokol nesneleri ve dinamik dispatch.
- [x] MIR `mem2reg` ve temel sadeleştirmeler (`simplify`, `Rvalue::Phi`).

### P2 — Kendi x86-64 backend'i
- [x] P2.1: `aurora-x64` crate iskeleti, Win64 ABI modülü, stack-slot tabanlı
  skaler/kontrol akışı lowering'ı, string rodata'sı, `println`/`print` ve
  `av_*` runtime sınırı, başlangıçta `clang` ile assemble/link hattı (P2.6'da
  kendi encoder/COFF hattıyla değiştirildi), `aurora aot --backend x64` +
  `--emit-asm`, LLVM/x64 diferansiyel test iskeleti.
- [x] P2.2: Skaler kapsamın derinleştirilmesi ve kontrol akışı uç durumları:
  tamsayı genişlikleri/wrap/unsigned bölme-kalan, kaydırmalar, bit işlemleri,
  `char`/`bool` karşılaştırma-cast-match, `f32`/`f64` `%`/`**`/NaN ve
  float→tamsayı cast'leri, kısa devre mantık, `if`/`match`/döngü kenar
  durumları, Phi kenar trampolineleri (paralel kopya), çoklu argüman ABI,
  string birleştirme/cast'leri ve `math.*`/`bit.*`/`str.*` native'leri;
  char literal desenleri parser'da, CLI parse hata raporlaması düzeltildi.
- [x] P2.3: Aggregate (struct/enum/tuple/array) ve bellek/deref lowering'ı:
  modül-duyarlı yapı/enum hizalaması (`sizeof`/`alignof` dahil), struct/tuple/
  sabit-array kopyalama ve projeksiyonları, enum etiketi/payload kelimeleri,
  struct/tuple-tipli varyantlar, `match` downcast/guard/desen bağlamaları,
  aggregate parametre/dönüş (Win64 sret) ABI'sı, `[T]` dinamik array'leri
  (`push`/`len`/indeks), `mem.alloc::<T>`/`mem.free`, `alloc`/`free`,
  `ptr.*` ham bellek erişimi, `AddressOf`/`ref`/`ref mut` ve `Deref`.
- [x] P2.4: Closure ve fonksiyon değerleri (`{ fn_ptr, env_ptr }`, heap
  ortam, gizli `env` argümanlı dolaylı çağrılar ve aggregate sret dönüşleri),
  protokol dispatch'i (`WrapProtocol`/`ProtocolTag`/`UnwrapProtocol`, heap
  kutulama, etiket switch'i, protokol değerlerinin parametre/dönüş olarak
  taşınması) ve `Callee::Intrinsic` (`mem.copy`/`mem.fill` → `memcpy`/
  `memset`); ilgili x64 entegrasyon ve MIR lowering testleri.
- [x] P2.5: Linear-scan register allocation ve peephole iyileştirmeleri:
  frame-slot aralıkları lineer taramayla callee-saved GPR'lara (`rbx`, `rsi`,
  `rdi`, `r12`–`r15`) atanır; backedge aralıkları genişletilir, uygun olmayan
  slot'lar stack'te kalır, prologue/epilogue save-restore üretir. Peephole
  geçişleri slot store→load forwarding, gereksiz kopya/fallthrough `jmp` ve
  ölü frame store elemesi yapar; x64 unit/entegrasyon testleri eklendi.
- [x] P2.6: Object üretimi, toolchain bağımsızlığı, LLVM paritesi ve
  varsayılan backend: backend-local Intel-sözdizimi x86-64 encoder'ı
  (`encoder.rs`) ve Windows x64 COFF object yazıcısı (`coff.rs`); aynı bölüm
  etiketleri doğrudan rel32, dış/bölümler arası hedefler
  `IMAGE_REL_AMD64_REL32`, `.text`/`.rdata`, sembol/string table ve
  `generate_object`/`assemble_text` API'leri. `compile_module` kendi object'ini
  üretip yalnızca `aurora_runtime.c` derlemesi ve linklemeyi sisteme bırakır;
  `AURORA_CC`/`AURORA_LINKER`, `clang`, `gcc`/`cc`, `lld-link`/`link` adayları
  arasında hata/unavailable durumunda sırayla fallback yapar. `aurora aot`
  varsayılanı x86-64 backend'i olur (`--backend bytecode|mir` opt-in);
  encoder/COFF unit testleri, object/geçersiz assembly testleri, varsayılan
  backend, toolchain override/fallback ve x64–MIR/LLVM–VM parite CLI testleri
  eklenir.

> Ayrıntılar: [`docs/mir.md`](docs/mir.md)

