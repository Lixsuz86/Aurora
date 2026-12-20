# Aurora MIR (P1)

MIR, Aurora'nın semantik analiz ile kod üretimi arasındaki **tipli ara
temsilidir**. Amaç, her backend'in kaynak tiplerini yeniden tahmin etmesini
önlemek ve VM ile native yolların aynı program temsili üzerinde çalışmasını
sağlamaktır.

## Neden MIR?

Önceki hat doğrudan iki yola ayrılıyordu:

```
AST -> bytecode VM
AST -> bytecode -> LLVM IR
```

Sema tipleri yalnızca doğrulama sırasında kullanıyor, sonucu dışarı
vermiyordu. MIR bu bilgiyi kalıcı hale getirir:

- her local açık bir `MirType` taşır,
- her ifade tipli bir `Rvalue` üretir,
- kontrol akışı basic block'lara ve açık terminator'lara ayrılır,
- struct/enum/tuple/array kurulumu `Aggregate` olarak temsil edilir.

## Model

```
Module
  structs: [StructDef]
  enums:   [EnumDef]
  functions: [Function]

Function
  params:    [LocalId]
  return_ty: MirType
  locals:    [LocalDecl { name, ty, mutable, is_param }]
  blocks:    [BasicBlock]
  entry:     BlockId

BasicBlock
  statements: [Statement::Assign { place, value }]
  terminator: Goto | If | SwitchInt | Return | Unreachable

Place
  local + projections (.field, [index], .*)
```

MIR başlangıçta **slot tabanlıdır**: her atama bir `Place`'e yazar, her okuma
`Operand::Copy` ile kopyalar. `aurora_mir::optimize_module` bu temsili
sadeleştirir (bkz. [Optimizasyonlar](#optimizasyonlar)):
`mem2reg` uygun local'ları `__ssa.<local>.<n>` SSA değerlerine dönüştürür ve
birleşme noktalarına `Rvalue::Phi(edges)` atamaları ekler; `simplify` kopya
yayma ve ölü atama elemesi yapar. `Rvalue::Phi` kenarı `(önceki_blok, değer)`
çiftidir; LLVM indirgemesi değeri her önceki bloğun terminator'ünden önce phi
hedefinin slotuna yazar, böylece geri kenarlar blok sırasından bağımsızdır.

## İndirgeme kapsamı (P1 ilk dilim)

Şu an AST→MIR indirgemesi şunları kapsar:

- `def`, parametreler, dönüş tipi, erken `return`
- `let` / `var` / `const`, blok kapsamı ve gölgeleme
- tamsayı, float, bool, string, char ve nil sabitleri
- aritmetik, karşılaştırma, bit işlemleri, `**`, `??`
- kısa devreli `&&` / `||`
- `if` / `else`, blok değerleri, `while`, `for` (range), `loop`,
  `break` / `continue`
- fonksiyon çağrıları, modül çağrıları (`math.sqrt`), metot çağrıları
- `struct` kurulumu, alan erişimi, `extend` metotları
- `enum` unit/tuple/struct varyantları
- dizi/tuple/range aggregate'leri, `as` cast, `sizeof` / `alignof`
- `ref` / `ref mut` ve pointer indeksleme/projeksiyonları
- `match`: literal, wildcard, değişken bağlama, tuple/struct enum
  varyantları ve guard'lar. Enum etiketi `Discriminant`, varyant payload'ı
  `Downcast` projeksiyonu ile okunur.
- lambda'lar / closure'lar: yakalanan değişkenler `__env.<id>` struct'ında
  taşınır, closure değeri `{ fn_ptr, env_ptr }` çiftidir; çağrılar `env`
  pointer'ını gizli ilk argüman olarak geçirir.
- dizi iterasyonu ve destructuring: `for x in dizi`, `for (a, b) in çiftler`
  ve enum/tuple desenli `for` döngüleri `len` + `array.get` çağrılarına
  indirgenir; sayısal range `for`'u ayrı hızlı yoldur.
- protokol nesneleri `WrapProtocol` / `UnwrapProtocol` / `ProtocolTag` ile
  temsil edilir; `protocol` çağrıları çalışma zamanı etikete göre dinamik
  dispatch edilir.
- generic enum'lar `Option$i64` gibi manglanmış adlarla talep üzerine
  örneklenir; varyant kurulumları ve generic enum desenleri bu örneğe
  yönlendirilir.

Henüz indirgenmeyenler açık `LowerError` üretir:

- string literal desenleri
- brace-form enum kurulumlarının ifade bağlamında bazı biçimleri

## Doğrulayıcı

`aurora_mir::verify_module` şunları denetler:

- entry ve branch hedeflerinin geçerliliği,
- her basic block'un bir terminator ile bitmesi,
- local ve projeksiyon geçerliliği,
- atama, dönüş değeri ve `if` koşulu tipleri,
- struct alan sayısı/tipleri ve enum varyant varlığı.

`Unknown` tipi hoşgörülüdür; çözülemeyen stdlib imzaları yanlış pozitif
üretmez. Somut tip uyuşmazlıkları hata olarak raporlanır.

## Kullanım

```bash
cargo run -p aurora-cli -- mir examples/fibonacci.au
```

Komut dosyayı lexer/parser/sema'dan geçirir, MIR'e indirger, doğrular ve
metinsel MIR'i stdout'a yazar:

```text
def abs(_0: i64) -> i64 {
    locals {
        _0: i64 (param);
        _1: i64 (mut);
    }
    bb0:
        _2 = _0 < 0
        if _2 then -> bb1 else -> bb2
    bb1:
        _3 = -_0
        return _3
    bb2:
        _1 = _0
        return _1
}
```

## Native backend (P1.3)

Tipli MIR doğrudan LLVM IR'a indirgenebilir. İlk dilim skaler değerleri
native LLVM tipleriyle (`iN`, `float`/`double`, `i1`, `ptr`) taşır; `%av`
kutulaması yalnızca runtime sınırında (`println`, `av_*` yardımcıları)
kullanılır. Bu yol opt-in'dir; varsayılan hâlâ bytecode backend'idir.

```bash
cargo run -p aurora-cli -- aot examples/fibonacci.au --backend mir -o fib
cargo run -p aurora-cli -- aot examples/fibonacci.au --backend mir --emit-llvm
```

İlk dilim fonksiyonları, skaler local'leri, aritmetiği, karşılaştırmaları,
cast'leri, `if`/`while`/`loop` kontrol akışını, doğrudan çağrıları,
`println`/`print` ve stdlib native çağrılarını kapsar. Struct, tuple ve
sabit boyutlu array'ler LLVM literal aggregate tipleriyle taşınır; alan ve
indeks projeksiyonları GEP ile üretilir.

Boyutsuz `[T]` array'leri runtime'ın dinamik dizi nesnesiyle temsil edilir:
MIR değeri `AvArray*` pointer'ıdır, literal'ler `av_array_boxed_new` ile
kurulur ve elemanlar `Av` slot'larına kutulanır. `arr[i]` okuma/yazma
`array.get` / `array.set` native çağrılarına, `push`/`len`/`array.sum` ise
mevcut `%av` ABI'sine indirgenir; böylece dizi parametreleri ve dönüşleri
VM ile aynı mutasyon semantiğini paylaşır.

Enum'lar `{ i32, [N x i64] }` olarak temsil edilir: etiket ilk alanda,
varyant payload'ı kelime boyutunda hizalanmış dizide durur. `match`, etiket
karşılaştırmalarına ve varyant payload projeksiyonlarına indirgenir. Payload
alanları şimdilik yalnızca kelimeye sığan skaler/pointer tipleri olabilir;
string literal desenleri ve iç içe aggregate payload'ları `Unsupported`
olarak raporlanır.

`extend` bloklarındaki metotlar `Type.method` adıyla ayrı MIR fonksiyonlarına
indirgenir; çağrılar alıcıyı ilk argüman olarak geçirir. `mem.alloc::<T>(n)`
`MutPtr<T>` döndürür ve eleman boyutuyla çarpılan bayt sayısı runtime
allocator'ına verilir; `mem.free` aynı ABI üzerinden serbest bırakır. Ham
pointer indeksleme (`ptr[i]`) GEP tabanlı yükleme/yazmaya dönüşür. `ref`
ifadeleri yerel bir place'in adresini üretir, böylece `ref x` sonrası
`pointer[0]` okuma/yazma aynı GEP yolunu kullanır.

`cpu`, `bit`, `ptr` ve `math`/`str` modüllerinin sabit dönüş tipleri MIR
tip çözümüne eklendi; bu çağrılar `%av` ABI üzerinden native runtime
fonksiyonlarına bağlanır.

Generic fonksiyonlar çağrı yerinde monomorfize edilir: tip argümanları açık
`f::<T>(...)` sözdiziminden veya argüman tiplerinden çıkarılır, fonksiyon
`f$i64` gibi manglanmış adla ayrı bir MIR fonksiyonu olarak kuyruğa alınır ve
gövdesi bu tip bağlamalarıyla indirgenir. Tip argümanı çıkarılamayan çağrılar
`LowerError` üretir.

Generic struct'lar da `Point$i64` gibi manglanmış adlarla talep üzerine
örneklenir: alan tipleri tip bağlamalarıyla çözülür, `Point<i64>` tip
ifadeleri ve `Point(x: ...)` literalleri bu örneğe yönlendirilir; anotasyon
yoksa alan değerlerinden tip argümanları çıkarılır. Generic `extend` blokları
`Point$i64.first` gibi alıcı örneğine özel metot fonksiyonları üretir.
Generic enum instansiyasyonu aynı mekanizmayla çalışır: `Option<i64>` tipi ve
`Option.Some(x)` gibi kurulumlar `Option$i64` örneğine yönlendirilir, desenler
ve `match` kolları da manglanmış enum tanımını kullanır.

Lambda'lar `__env.<id>` struct'ı ve `__fnref.<ad>` thunk'ı üretir: thunk
yakalanan ortam pointer'ını ilk gizli parametre olarak alır, closure değeri
LLVM'de `{ ptr, ptr }` olarak taşınır ve dolaylı çağrılar bu kilitli fonksiyon
değerini `Callee::Indirect` üzerinden çağırır. Fonksiyon değerleri ve
metot referansları aynı gösterimi paylaşır.

`protocol` nesneleri iki alanlı bir değer olarak taşınır: uygulayıcı tipin
pozitif etiketi (`i64`) ve değerin heap'e kutulanmış pointer'ı. `extend` ile
protokolü karşılayan tiplerin listesi çağrı yerinde bilinir; protokol metodu
çağrısı `ProtocolTag` etiketini uygulayıcı etiketleriyle karşılaştıran bir
zincire indirgenir, eşleşen kolda `UnwrapProtocol` değeri hedef tipe açar ve
somut metodu doğrudan çağırır.

## Optimizasyonlar

`aurora_mir::optimize_module` her MIR fonksiyonuna iki geçiş uygular:

- **`mem2reg`**: adres alınmamış, projeksiyonsuz ve skaler tipli local'ları
  SSA'ya yakın biçime çevirir. Uygun local'lar `__ssa.<local>.<sayaç>`
  local'larına ayrılır, birleşme noktalarına `Rvalue::Phi` atamaları eklenir
  ve projeksiyon index operand'ları da yeniden yazılır. Parametreler, adresi
  alınan local'lar, `Unit`/`Never`/`Unknown` tipleri ve `__ssa.`/`__phi.`
  adlı geçici local'lar kapsam dışıdır; içinde `Phi` bulunan fonksiyonlarda
  geçiş tekrar çalıştırılmaz.
- **`simplify`**: blok içi kopya yayma ve saf ölü atama elemesi. Adresi alınan
  local'larda kopya yayma ve ölü atama silme güvenlik için engellenir.

`lower_to_mir` optimizasyonları uygulayıp ardından `verify_module` çağırır.
Native MIR hattı optimize edilmiş MIR'i kullanır; VM tarafı kendi bytecode
yolunu korur.

## P2: x86-64 backend'i

`aurora-x64` crate'i yalnızca tipli MIR'i tüketir; `aurora-vm`, bytecode ve
LLVM IR hattına bağımlı değildir. Ortak C ABI runtime'ı (`av_*`) artık
`aurora-runtime` crate'inde yaşar ve LLVM ile x86-64 backend'leri tarafından
paylaşılır.

P2.1 dilimi uçtan uca hattı kurar:

- **Win64 ABI izolasyonu** (`abi.rs`): argüman register tabloları, 32 baytlık
  shadow space ve stack argüman offset'leri ABI modülünde tutulur; System V
  desteği sonraki bir dilimde aynı arayüz üzerinden eklenecektir.
- **Stack-slot tabanlı lowering** (`assembler.rs`): tüm local ve geçici
  değerler `[rbp - offset]` yuvalarında yaşar. Skaler sabitler, kopyalama,
  tamsayı/float/bool ikili ve tekli işlemler, karşılaştırmalar, cast/coerce,
  `if`/`goto`/`switch`/`return`, kullanıcı fonksiyon çağrıları (Win64
  register/stack argümanları), `Phi` kenar yazımları ve `println`/`print`
  runtime sınırı desteklenir.
- **Runtime sınırı**: skaler değerler native register/stack'te taşınır;
  `println`/`print`, string birleştirme/karşılaştırma ve runtime cast'leri
  `av_*` C ABI'si üzerinden çalışır. String literaller `.rdata` bölümüne
  yerleştirilir.
- **Toolchain hattı**: üretilen Intel sözdizimi assembly geçici dizine
  yazılır; başlangıçta `aurora_runtime.c` ile birlikte `clang` kullanılarak
  derlenip bağlanırdı. P2.6'dan itibaren object backend içindeki
  encoder/COFF yazıcısıyla üretilir ve yalnızca runtime derleme/linkleme
  sisteme bırakılır. `--emit-asm` üretilen `.s` dosyasını korur.
- **Diferansiyel testler**: skaler/kontrol akışı, Fibonacci, string dönüşleri,
  karışık register/stack argümanları ve CLI üzerinden `--backend x64` çıktısı
  VM/LLVM çıktısıyla karşılaştırılır.

P2.2 dilimi skaler kapsamı ve kontrol akışı uç durumlarını derinleştirir:

- **Tamsayı genişlikleri**: `i8`/`i16`/`i32`/`i64` ve işaretsiz karşılıkları
  için wrap/trunc/sign-extend, unsigned bölme-kalan, tamsayı karşılaştırmaları,
  `<<`/`>>`, `&`/`|`/`^`/`~`; float↔tamsayı cast'leri (2^63 eşiği ve wrap,
  `i64`/`u64`), `bool`/`char` cast'leri ve `char` Eq/Ne karşılaştırmaları.
- **Float uç durumları**: `f32`/`f64` `%` (`fmod`/`fmodf`), `**` (`pow`/`powf`),
  NaN karşılaştırmaları ve `f32` karşılaştırmaları.
- **Kontrol akışı**: kısa devre `&&`/`||`, `for`/`while`/`loop`
  `break`/`continue`/değerli `break`, iç içe döngüler, `match` tamsayı/bool/char
  literal desenleri (parser'da char literal deseni dahil). Phi kenar yazımları
  hedef blok girişi yerine kenar trampolinelerinde uygulanır; böylece swap gibi
  paralel kopyalar birbirinin üzerine yazmaz.
- **String ve native'ler**: `string + skaler` birleştirmesi, `as string`
  cast'leri, `str.char_at` ve `math.*`/`bit.*`/`str.*` skaler native'leri.
- **CLI hata raporlaması**: `run`/`build`/`aot`/`mir`/`check` parser hatalarını
  artık kısmi parse sonucuyla yutmadan raporlar ve başarısız döner.
- **Testler**: x64 entegrasyon testleri genişlik/cast/float/char/bool/string ve
  kontrol akışı kenar durumlarını çalıştırır; CLI testi x64 ile MIR çıktısını
  karşılaştırır ve sözdizimi hatalarının raporlandığını doğrular.

P2.3 dilimi aggregate (struct/enum/tuple/array) ve bellek/deref lowering'ını
ekler:

- **Layout**: `layout.rs` struct/tuple/sabit array/enum boyut ve hizalamalarını
  modül tanımlarından hesaplar; `sizeof`/`alignof` LLVM ile paritedir. Enum
  düzeni `{ i32 tag, [N x i64] payload }` şeklindedir; payload alanları
  `bool`/`char`/`string`/pointer/≤64-bit tamsayı/`f32`/`f64` kelimeleriyle
  sınırlıdır, aggregate payload'lar `Unsupported` raporlar.
- **Aggregate değerler ve projeksiyonlar**: struct/tuple/sabit array/enum
  kurulumları ile alan/indeks erişimleri frame slot'larında inline tutulur;
  aggregate atamaları, argümanları ve sabit array kopyaları register tabanlı
  `memcpy` yardımcılarıyla taşınır. Aggregate parametreler çağıranda slot
  adresiyle geçirilir; aggregate dönüşler Win64 sret gizli pointer'ını (`r10`)
  kullanır. Enum `match`'i etiketi `movsxd` ile okuyan `discriminant`,
  `Downcast`, payload field/index projeksiyonları, struct/tuple-tipli
  varyantlar ve guard'lı desen bağlamaları desteklenir.
- **Dinamik array ve bellek**: `[T]` dinamik array'leri runtime
  `av_array_boxed_new`/`av_copy` sınırıyla kutulanır; `push`, `len`, `arr[i]`
  okuma/yazma ve `for` iterasyonu desteklenir. `mem.alloc::<T>`/`mem.free` ve
  `alloc`/`free` `av_native_alloc`/`av_native_free` üzerinden çalışır; `ptr.*`
  ham bellek erişimi, `AddressOf`, `ref`/`ref mut` ve `UnOp::Deref`/
  `Projection::Deref` lowering'ı eklenmiştir.
- **Testler**: x64 entegrasyon testleri struct/enum/tuple/sabit ve dinamik
  array'leri, mixed-tipli aggregate'leri, `sizeof`/`alignof` değerlerini, sret
  ve çoklu aggregate argümanlarını, `mem.alloc`/`mem.free`/`ptr.*` ve
  `ref`/`ref mut` erişimlerini çalıştırır ve üretilen assembly'de aggregate/
  bellek lowering'ını doğrular.

P2.4 dilimi closure, protokol dispatch ve intrinsics desteğini ekler:

- **Closure'lar ve fonksiyon değerleri**: `Rvalue::Closure` hedef fonksiyonun
  adresini ve yakalanan değerlerden oluşan `__env.<id>` struct'ının heap
  kopyasını `{ fn_ptr, env_ptr }` biçiminde 16-byte frame slot'una yazar;
  yakalanan aggregate'ler `memcpy` ile taşınır, ortam yoksa `env_ptr = 0`
  olur. `Callee::Indirect` closure slot'undan fonksiyon ve ortam
  pointer'larını okuyup `env` pointer'ını Win64 ABI'sinde gizli ilk argüman
  olarak geçirir; skaler ve aggregate (sret) dönüşler desteklenir. Closure
  değerleri parametre, dönüş ve yüksek mertebeden çağrı zincirlerinde
  taşınabilir.
- **Protokol dispatch**: `WrapProtocol` operand değerini heap'te kopyalayıp
  `{ tag, boxed_ptr }` üretir; `ProtocolTag` ilk 8 baytı `i64` olarak okur,
  `UnwrapProtocol` ikinci 8 baytı pointer olarak alıp hedef tipi yükler.
  `lower.rs`'in ürettiği etiket karşılaştırma zinciri
  `SwitchInt`/`Downcast`/somut metot çağrısıyla çalışır; protokol değerleri
  parametre, dönüş (sret) ve yerel değişken olarak taşınabilir.
- **Intrinsics**: `mem.copy`/`mem.fill` MIR'de `Callee::Intrinsic` olarak
  düşürülür; x64 backend bunları sırasıyla `memcpy` ve `memset` çağrılarına
  indirger. Bilinmeyen intrinsics açık `Unsupported` raporlar.
- **Testler**: x64 entegrasyon testleri protokol dispatch'ini, protokol
  değerlerinin fonksiyonlar arasında taşınmasını, lambda/closure ve fonksiyon
  değerlerini (yakalama, mutable yakalama, iç içe closure, closure argüman ve
  dönüşleri), `mem.copy`/`mem.fill`'i çalıştırır; assembly'de closure ortamı
  için `malloc`, dolaylı `call r11`, protokol etiket karşılaştırması ve
  intrinsics için `memcpy`/`memset` çağrılarını doğrular. MIR lowering testi
  `mem.copy`/`mem.fill`'in `Callee::Intrinsic` olarak düştüğünü denetler.

P2.5 dilimi backend-local optimizasyon pass'lerini ekler:

- **Linear-scan register allocation** (`optimize.rs`): emitter'ın `alloc_slot`
  çağrılarıyla kaydettiği 8-byte skaler frame slot'ları, ilk/son
  referanslarından türetilen satır aralıklarıyla temsil edilir. Adresi `lea`
  ile alınan, interior offset erişimi olan veya desteklenmeyen biçimde
  kullanılan slot'lar stack'te kalır. Backward branch span'ına düşen slot
  aralıkları tüm span boyunca canlı tutulur; lineer tarama uygun slot'ları
  ABI callee-saved GPR havuzuna (`rbx`, `rsi`, `rdi`, `r12`–`r15`) atar,
  baskı altında referans sayısı az olan aralıklar spill edilir. Slot
  yazma/okuma register hareketlerine çevrilir (`mov`/`movzx`/`movsx`/
  `movsxd` alt-genişlikleri, `movsd`/`movss` → `movq`/`movd`). Kullanılan
  callee-saved register'lar prologue'da frame slot'larına kaydedilir,
  epilogue'da geri yüklenir; frame boyutu save alanı, shadow space ve stack
  argümanlarıyla 16-byte hizalıdır.
- **Peephole geçişleri**: straight-line bölgelerde slot store→load forwarding
  (aynı genişlik, çakışan kısmi yazmalarda cache invalidation, call/label/
  alias store'larında temizleme), ardışık gereksiz kopya/swap silme,
  fallthrough `jmp` silme (Phi kenar trampoline'ları korunur) ve hiç okunmayan/
  adresi alınmayan frame slot'larına yapılan ölü store elemesi uygulanır.
- **Pass sırası**: peephole → ölü store elemesi → peephole → register
  allocation/rewrite → peephole → ölü store elemesi → peephole.
- **Testler**: `optimize.rs` unit testleri forwarding, alias/overlap
  invalidation, spill, loop aralığı, rewrite ve ölü store davranışlarını;
  x64 entegrasyon testleri callee-saved save/restore, parametre slot'larının
  register'a dönüşmesi, peephole temizliği ve register promotion altında
  döngü/çağrı/float/küçük genişlik çalışma zamanı doğruluğunu denetler.

P2.6 dilimi object üretimini backend içine taşır, toolchain bağımsızlığını
tamamlar ve x86-64 backend'ini varsayılan yapar:

- **Kendi x86-64 encoder'ı** (`encoder.rs`): backend'in ürettiği Intel
  sözdizimi assembly alt kümesi satır bazlı ayrıştırılıp doğrudan makine
  koduna çevrilir; GPR/XMM, bellek operandları (SIB/rip-relative dahil),
  ALU/bit/kaydırma, genişletme, float/SSE, dallanma, çağrı ve `movabs`
  biçimleri desteklenir. Aynı bölümdeki etiketler doğrudan rel32 olarak
  çözülür; dış veya bölümler arası hedefler `IMAGE_REL_AMD64_REL32`
  relocation'ı olarak kaydedilir.
- **COFF object yazıcısı** (`coff.rs`): Windows x64 (`IMAGE_FILE_MACHINE_AMD64`)
  relocatable object üretir. `.text` kodunu, `.rdata` string/veri bölümünü,
  global/bölüm-içi/undefined sembolleri ve uzun isimler için string table'ı
  yazar. `generate_object` ve `assemble_text` API'leri dış assembler
  çağırmadan object döndürür; `aurora` hattı runtime'ı derlemek ve linklemek
  dışında sisteme bağımlı değildir.
- **Toolchain bağımsızlığı ve fallback**: `aurora_runtime.c` yalnızca sistem C
  derleyicisiyle `-c` ile derlenir, ardından modül ve runtime object'leri
  aday linkerlarla bağlanır. Aday sırası `AURORA_CC`/`AURORA_LINKER`, `clang`,
  `gcc`/`cc`, `lld-link`/`link` ve bilinen kurulum yollarıdır; bulunamayan
  veya başarısız olan adaylarda sıradaki denenir. Clang sürücüsüyle
  derleme/linklemede `-Wno-override-module` geçirilir.
- **Varsayılan backend**: `aurora aot` artık varsayılan olarak tipli MIR
  tüketen x86-64 backend'ini kullanır; LLVM (bytecode) ve MIR→LLVM yolları
  `--backend bytecode` / `--backend mir` ile opt-in kalır. `--emit-asm` x64
  assembly'ini korur.
- **Testler**: encoder/COFF unit testleri instruction byte'larını, etiket ve
  relocation çözümünü, COFF header/bölüm/sembol/string table'ını doğrular;
  x64 entegrasyon testleri object üretimini ve geçersiz assembly reddini
  kapsar. CLI testleri varsayılan backend'in x86-64 olduğunu, `AURORA_CC`/
  `AURORA_LINKER` override ve fallback'ini, x64 çıktısının desteklenen
  programlarda MIR/LLVM ve VM çıktısıyla paritesini doğrular.

Halen kapsam dışı MIR yapıları (aggregate enum payload'ları, `Constant::Nil`,
bilinmeyen intrinsics) açık `Unsupported` hatalarıyla raporlanır. x64 hedefi
Windows x64 MS ABI'dır; cross-target (`--target`), `--lto` ve System V ABI
henüz desteklenmez. Tamsayı `**` iki backend'de de henüz desteklenmez; VM'in
bilinen skalar sapmaları (ör. `char` yazdırma/cast, `u8` trunc, float `%`)
x64/LLVM hattında görülmez.

## Sonraki adım

P1 ve P2 (P2.1–P2.6) tamamlandı. Sonraki adımlar:

1. x64 backend kapsamını genişletme: System V ABI, cross-target ve `--lto`
   desteği.
2. LLVM/bytecode ve VM yollarındaki bilinen kapsam farklarının (ör. LLVM'de
   bazı aggregate/protocol örnekleri, VM'in skaler sapmaları) kapatılması.
