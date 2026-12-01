# Unseen

Unseen очищает текст по правилам Unicode 17 и показывает, где именно он изменился. Это движок полезняшки «Скрытые символы» на сайте simonenko. Он удаляет невидимые и bidi-символы, распознаёт похожие буквы в смешанных словах и доменных именах, снимает пробелы в конце строк и приводит переводы строк к LF. Зарегистрированные последовательности эмодзи сохраняются. Функции обрабатывают данные в памяти.

## JavaScript и WebAssembly

Установите `@meritt/unseen-wasm` из npm. Пакет содержит самостоятельный ES-модуль `unseen.js` и `unseen.wasm`. `load()` загружает соседний Wasm. Можно передать URL, `Response`, байты модуля или уже скомпилированный `WebAssembly.Module`. В последнем случае загрузчику не нужна сеть, в том числе внутри Worker.

```js
import { load } from '@meritt/unseen-wasm';

const engine = await load();
const source = '😀a\u200Bb';
const { output, edits, totals } = engine.scan(source);
// output === '😀ab'
// edits[0] = { start: 3, end: 4, reason: 'format' }
// source.slice(edits[0].start, edits[0].end) === '\u200B'
// totals.format = { spans: 1, bytes: 3 }
```

`scan` синхронен. Для строки `output` — строка, а полуоткрытые интервалы `start..end` адресуют единицы UTF-16 **исходной строки**. Для `ArrayBuffer` и представлений, включая `Uint8Array` и `DataView`, `output` — `Uint8Array`, а интервалы отсчитываются в байтах от начала переданного окна. Необязательное поле `with` содержит замену. `version` сообщает версию экземпляра, `unicodeVersion` — версию таблиц.

Отчёт хранит до 100 000 правок. При `truncated: true` используйте готовый `output` для копирования. И он, и `totals` охватывают весь текст. Счётчики `bytes` измеряют исходные байты UTF-8 даже для строкового входа.

## Rust

Установите крейт командой `cargo add unseen-core`. Методы принимают байты UTF-8. Для файлов `sanitize_file` учитывает имя и сигнатуру. Текстовый результат содержит очищенное тело, бинарный — определённые MIME-тип и расширение.

```rust
use unseen_core::{sanitize_text, sanitize_text_report};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input = "😀a\u{200B}b".as_bytes();
    let clean = sanitize_text(input)?;
    assert_eq!(clean, "😀ab".as_bytes());
    let report = sanitize_text_report(input)?;
    assert_eq!((report.edits[0].start, report.edits[0].end), (5, 8));
    Ok(())
}
```

Варианты `_with` принимают функцию отмены. Каждый вызов владеет своим состоянием. Ядро проверяет очищенный результат повторным проходом.

## Swift

Подключите пакет для macOS 27 или новее.

```swift
.package(url: "https://github.com/meritt/unseen.rs", exact: "0.2.0")
```

```swift
import Unseen

let source = "😀a\u{200B}b"
let report = try Unseen.sanitizeReport(source)
// report.output == "😀ab"
// report.edits содержит диапазоны String.Index на границах Unicode scalar исходника.
```

## Ограничения и отказы

Для текста предел входа и выхода — 100 МиБ. `too_large` означает превышение размера. `too_complex` означает исчерпание бюджета вычислений. Для обоих случаев можно сократить текст. `malformed` означает отказ по содержимому, например при невалидном UTF-8, одиночном суррогате в JS-строке или недопустимом управляющем символе. Если известно место отказа, отчёт возвращает в ошибке первый диапазон `at` и его причину. В JavaScript обработчик читает `error.code` и `error.at`.

Дополнительные коды — `unsupported_type` при обработке файла, `cancelled` при отмене и `verify_failed`, если повторная очистка изменила бы результат. Несовместимые версии обвязки и бинарника дают `version`. Фатальный сбой Wasm даёт `internal`. Следующая операция использует свежий экземпляр из скомпилированного модуля.

Правила применяются к тексту, включая исходный код и Markdown. Они снимают два конечных пробела жёсткого переноса Markdown. Перевод страницы FF сохраняется, пробел перед ним снимается. Слова и домены в одной письменности могут сохранять буквы-двойники. Результат предназначен для вывода как текст.

## Автор

[Алексей Симоненко](https://simonenko.xyz)

## Лицензия

MIT. Смотрите файл `LICENSE`.
