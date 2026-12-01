# Корпус проверки текста

Корпус фиксирует вердикт, выходные байты и расход бюджета текстовой обработки. JSON создаётся тестами из текущей реализации Go.

```bash
export GOTOOLCHAIN="go$(awk '$1 == "go" { print $2 }' go.mod)"
go test ./internal/sanitize ./internal/pipeline -run 'Test(Text|File)Corpus$'
go test ./internal/sanitize ./internal/pipeline -run 'Test(Text|File)Corpus$' -update-text-corpus
go test ./internal/sanitize -run '^TestTextCorpus$' -slow-text-corpus
```

| Запуск | Режим |
|---|---|
| Без флага | Сверка с JSON. Медленные случаи используют сохранённые результаты |
| `-update-text-corpus` | Пересчёт и запись JSON, включая медленные случаи |
| `-slow-text-corpus` | Повторная проверка медленных случаев, включая входы 100 MiB и исчерпание бюджетов |

## `text.json`

Вход — байты текста. Результат — `Reconstruct` и `Verify`. Применяется [политика текста](../../docs/architecture.md#6-санитизация-по-форматам). Так как стадии чередуются во входном потоке, вердикт отражает первую ошибку. Превышение выходного лимита перед недопустимым символом даёт `too_large`.

| Поле | Значение |
|---|---|
| `format` | Версия формата, `1` |
| `unicode_version`, `unicode_tables_sha256` | Версия Unicode и SHA-256 сгенерированных таблиц |
| `max_input_bytes` | Предел входа и выхода |
| `max_work`, `max_normalize_work` | Бюджеты фильтрации и нормализации на проход |
| `scalars_sha256` | Хеш записей для всех скаляров U+0000…U+10FFFF по возрастанию, с пропуском суррогатов |
| `random`, `cases` | Параметры генерации и именованные случаи |
| `work`, `verify_work` | Расход обеих стадий на Reconstruct и Verify. При отказе Reconstruct значение `verify_work` равно 0 |

Запись для хеша состоит из байта результата (`0` ok, `1` malformed, `2` too_large, `3` verify_failed), `work` и `verify_work` как big-endian uint64. Для `ok` добавляются длина как big-endian uint32 и байты результата.

## `files.json`

Вход — имя и тело файла. Проверяются отсев по расширению, распознавание типа, пропуск ведущего ID3v2, выбор подтипа текста, Reconstruct и Verify. Для бинарных файлов фиксируются тип и расширение. Квоты, отмена, `busy` и конфигурируемый `max_size` вне корпуса.

Запись для хеша состоит из байта результата (`0` ok, `1` unsupported_type, `2` too_large, `3` malformed, `4` verify_failed, `5` binary). Затем для `mime` и `ext` идут байт длины и байты значения. Для `ok` добавляются длина как big-endian uint32 и байты результата.

## Входы и случайные блоки

Именованный вход задаётся массивом `{hex, repeat}`. Сегмент повторяется `repeat` раз, сегменты конкатенируются по порядку. Для `ok` сохранены длина, SHA-256 и байты результата длиной до 256 байт.

Поток splitmix64 начинается с `seed`. Арифметика по модулю 2⁶⁴.

```text
state += 0x9E3779B97F4A7C15
z = (state ^ (state >> 30)) * 0xBF58476D1CE4E5B9
z = (z ^ (z >> 27)) * 0x94D049BB133111EB
return z ^ (z >> 31)
```

Тело содержит `1 + next() % max_tokens` токенов, каждый — `alphabet[next() % len(alphabet)]`. Для `files.json` перед телом выбирается `file_names[next() % len(file_names)]`. Хеш конкатенации записей каждого блока из `block_size` входов сверяется с очередным `blocks_sha256`.
