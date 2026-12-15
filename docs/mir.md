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

MIR başlangıçta **slot tabanlıdır**: SSA/phi yoktur. Her atama bir `Place`'e
yazar, her okuma `Operand::Copy` ile kopyalar. `mem2reg` benzeri bir geçiş
temsil oturduktan sonra eklenebilir.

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

Henüz indirgenmeyenler açık `LowerError` üretir:

- lambda'lar
- string literal desenleri
- dizi/destructuring tabanlı `for` (yalnızca range destekleniyor)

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
Generic enum instansiyasyonu henüz yoktur.

## Sonraki adım

P1'in devamı:

1. Lambda ve dizi iterasyonu indirgemesi.
2. Generic enum monomorfizasyonu ve generic enum desenleri.
3. Protokol nesneleri ve dinamik dispatch.
4. MIR sabit/ölü kod sadeleştirmeleri ve `mem2reg`.
5. `--backend mir` yolunu varsayılan yapmadan önce kapsam paritesi.

Kendi x86-64 backend'i (P2), MIR oturduktan sonra aynı temsil üzerinden
başlayacaktır.
