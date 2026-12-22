# Ramify — отчёты по этапам

## M0 · Аудит — пройден (2026-12-22)

**Доступный сценарий:** окно «Ramify GPUI smoke» с текстом, без браузера.
Флаг `--gpui-smoke` завершает приложение через 3 секунды после открытия окна.
С `gui` без этого флага окно закрывается обычной кнопкой закрытия.
Без `gui` прежняя заглушка печатает `Hello, world!`.

**Среда.** Arch Linux x86_64; `rustc` и `cargo` 1.100.0. Активен
Hyprland v0.57.2 (`ryoku wm status`), запущен Xwayland, `WAYLAND_DISPLAY=wayland-1`
и `DISPLAY=:0`. Проверенные через `pkg-config` компоненты сборочной среды:
fontconfig 2.18.4, FreeType 26.7.20, libxkbcommon 1.13.3, Wayland client
1.26.0, X11 1.8.14 и Vulkan 1.4.370. Системные пакеты не устанавливались.

**Зависимости.** Опциональный feature `gui` включает фиксированную пару
[`gpui`](https://crates.io/crates/gpui/0.3.0) и
[`gpui_platform`](https://crates.io/crates/gpui_platform/0.3.0) 0.3.0,
с бэкендами `wayland` и `x11`. Обе поставки Apache-2.0; источники
`Cargo.lock` — crates.io, без git-зависимостей. Независимый feature
`browser` включает CEF только на Linux; `gui` его не подтягивает.

### Команды GPUI

Из корня репозитория в том же графическом сеансе:

```sh
mkdir -p target/cargo-home target/cache target/config target/data target/state target/tmp
export CARGO_HOME="$PWD/target/cargo-home"
export XDG_CACHE_HOME="$PWD/target/cache" XDG_CONFIG_HOME="$PWD/target/config"
export XDG_DATA_HOME="$PWD/target/data" XDG_STATE_HOME="$PWD/target/state"
export TMPDIR="$PWD/target/tmp"
# Параметры, использованные для сборки в этой проверке:
export CARGO_BUILD_JOBS=4 CARGO_PROFILE_DEV_DEBUG=0

rustfmt --check --edition 2024 src/main.rs
timeout --kill-after=5s 20m cargo run --locked --no-default-features --features gui -- --gpui-smoke
timeout --kill-after=5s 45s env -u WAYLAND_DISPLAY cargo run --locked --no-default-features --features gui -- --gpui-smoke
```

Второй запуск рассчитан на уже собранный бинарник; сохраните `DISPLAY`
и `XDG_RUNTIME_DIR`. Лог
`GPUI window opened: backend=...` сообщает выбранный в рантайме бэкенд.
Независимая проверка на Hyprland, пока окно открыто: в другом терминале
выполните `hyprctl -j clients` и найдите заголовок `Ramify GPUI smoke`.
У окна с `mapped: true` поле `xwayland` различает нативное окно (`false`)
и XWayland (`true`). Успешная сборка сама по себе не подтверждает запуск.

### Результаты

- Форматирование: `rustfmt --check --edition 2024 src/main.rs` — прошло.
- Заглушка: `rustc --edition 2024 src/main.rs -o target/ramify-placeholder && target/ramify-placeholder`
  — вывела `Hello, world!`.
- Wayland: код выхода `0`, `GPUI window opened: backend=Wayland`. Hyprland
  зарегистрировал `mapped: true`, `xwayland: false`.
- XWayland (`env -u WAYLAND_DISPLAY`): код выхода `0`,
  `GPUI window opened: backend=X11`. Hyprland зарегистрировал `mapped: true`,
  `xwayland: true`.
- Оба запуска завершились по таймеру GPUI, не по внешнему `timeout`;
  после выхода не осталось ни этих процессов, ни их окон.
  Логи и снимки реестра окон: `target/gpui-{wayland,xwayland}.log` и
  `target/gpui-{wayland,xwayland}-compositor.json`. Повторено после добавления
  CEF; предупреждение об имени снято через `[lib] name = "ramify"`, имя пакета
  и исполняемого файла не изменилось.
- Отдельный сеанс Xorg, другие ОС/архитектуры и интерактивный ввод не проверялись.

### CEF: поставка и команды

`cef` и `cef-dll-sys` зафиксированы в `Cargo.lock` на `158.1.1+158.0.7`
(Apache-2.0 или MIT для Rust bindings). С согласия пользователя скачан
[дистрибутив CEF Linux x86_64 minimal](https://cef-builds.spotifycdn.com/cef_binary_158.0.7%2Bg8900448%2Bchromium-158.0.8127.108_linux64_minimal.tar.bz2):
CEF `158.0.7+g8900448`, Chromium `158.0.8127.108`, архив 339832832 байта,
распаковка ~1,6 ГиБ. Локальный SHA-256 совпал с опубликованным:
`c3000d1c405d083ecc8607908a1c211a1ea069c208a129de32d1fdf462381085`.
CEF распространяется на условиях BSD (`LICENSE.txt`); лицензии Chromium
и сторонних компонентов — в `CREDITS.html`. Оба файла есть в поставке.

В `target/cef-artifacts/staged-cef-158.0.7` подготовлены `archive.json`,
ссылки на `libcef.so`, ICU, V8 snapshot, пакеты `.pak` и `locales/`, а также
заголовки поставки. `ldd` для `libcef.so` не показал отсутствующих библиотек.
Setuid helper в рабочем каталоге отсутствует; настройки системы не менялись.

Из корня проекта, с теми же локальными Cargo/XDG-каталогами, что выше:

```sh
export CEF_PATH="$PWD/target/cef-artifacts/staged-cef-158.0.7"
export CEF_DOWNLOAD_URL=http://127.0.0.1:1  # не скачивать другой архив при ошибке пути
export LD_LIBRARY_PATH="$CEF_PATH"         # наследуется подпроцессами
export RAMIFY_CEF_PROFILE="$(mktemp -d "$PWD/target/cef-smoke.XXXXXX")"
ulimit -c 0

cargo fmt --check
cargo check --workspace --locked --features browser
cargo test --workspace --locked --features browser
timeout --kill-after=5s 120s cargo run --locked --features browser -- --cef-smoke
```

Для каждого прогона нужен новый пустой каталог `RAMIFY_CEF_PROFILE`. CEF
обрабатывает дочерние процессы через `cef_execute_process` до разбора флагов
Ramify, используя тот же `target/debug/Ramify`. Browser smoke использует
внеэкранный OSR с Ozone/X11 в сеансе XWayland и только встроенную страницу
`data:` с `default-src 'none'`, не запрашивая URL пользователя.

### CEF: результат и доказательство изоляции

- Форматирование и сборочная проверка прошли; `cargo test` — 7 тестов
  прошли. Отдельный запуск с неполным `CEF_PATH` при прежнем `LD_LIBRARY_PATH`
  вернул код `1` и `CEF smoke failed: missing CEF resource: …/locales/en-US.pak`
  до инициализации.
- Smoke вернул `0`: `CEF initialized`, `CEF OSR paint: 128x128, diagnostic
  center pixel matched`, `CEF browser closed`, `CEF shutdown complete`.
  CEF также сообщил об отсутствующем интерфейсе D-Bus
  `org.freedesktop.portal.Secret`; это не остановило прогон.
- PID renderer установлен по потоку `RamifyCefProbe`, который создаёт только
  обработчик V8-контекста встроенной страницы. На Linux этот дочерний процесс
  сохранил argv zygote, поэтому один `--type` не идентифицирует renderer.
  В одном прогоне из `/proc` получены:

  | Показатель | Browser 210178 | Renderer 210383 |
  |---|---|---|
  | `NSpid` | `210178` | `210383 15 1` |
  | PID namespace | `4026531836` | `4026533380` |
  | User namespace | `4026531837` | `4026533313` |
  | Network namespace | `4026531833` | `4026533319` |
  | `NoNewPrivs` | `0` | `1` |
  | `Seccomp` / `Seccomp_filters` | `0` / `0` | `2` / `1` |

- В командных строках browser и renderer, полученных из колбэков CEF,
  и в их `/proc/.../cmdline` не было проверенных флагов обхода sandbox,
  TLS и web security (`checked bypass switches present=[]`). В отдельной
  ветке Chromium zygote наблюдался штатный
  `--no-zygote-sandbox`; Ramify флаг не задаёт, и renderer прошёл через другую
  ветку с отдельными пространствами имён и собственным seccomp-фильтром.
  Защита остальных служебных процессов не оценивалась. После
  `cef_shutdown` не осталось наблюдавшихся потомков или участников сеанса
  прогона. `ss -xnp` подтвердил UNIX-соединение процесса CEF с XWayland.
  Логи: `target/cef-final.log`, `target/cef-final-processes.json`.

Для повторной проверки из другого терминала во время прогона найдите
PID browser в строке `CEF smoke starting: pid=…`, а PID renderer — из
`/proc/<pid>/task/<tid>/comm` с именем потока `RamifyCefProbe`. Для обоих PID:

```sh
grep -lxs RamifyCefProbe /proc/[0-9]*/task/[0-9]*/comm 2>/dev/null
grep -E '^(PPid|NSpid|NoNewPrivs|Seccomp|Seccomp_filters):' "/proc/$pid/status"
readlink "/proc/$pid/ns/"{pid,user,net}
tr '\0' '\n' < "/proc/$pid/cmdline" |
  grep -E '^--(no-sandbox|disable-.*sandbox|no-zygote(-sandbox)?|single-process|disable-web-security|ignore-certificate-errors|allow-insecure-localhost)(=|$)'
```

Отдельный прогон CEF на нативном Wayland, интерактивный ввод, публичные сайты
и другие платформы не проверялись. Lead повторил оба запуска GPUI и запуск
CEF OSR: ожидаемый пиксель диагностической страницы получен, завершение
штатное. Независимые проверки GPUI и доступности защищённого CEF закрывают
M0. Следующий шаг — интеграция циклов GPUI и CEF в M1 и повторная проверка
изоляции renderer на итоговой сборке.

## M1 · Проверка интеграции — автоматизированный прогон выполнен

**Доступный сценарий:** запустить `python3 fixtures/serve.py` и с окружением
из раздела CEF выполнить `cargo run --locked --features browser`. Вытянуть
ссылку или картинку-ссылку на пустое место. На холсте появляются отдельная
живая страница и линия; целевая страница не загружается до сброса.

**Файлы:** `src/browser.rs` — реестр экземпляров и защита от устаревших
событий; `src/cef_adapter.rs` — внеэкранные кадры, цикл CEF и жест;
`src/ui.rs` — карточки, ввод, контур и линия; `src/{canvas,domain}.rs` —
преобразования и граф; `fixtures/` — локальные страницы и счётчики.

**Проверки:** `cargo fmt --check`, `cargo check --workspace --locked --features browser`,
`cargo test --workspace --locked --features browser` (14 тестов),
`cargo clippy --workspace --all-targets --locked --features browser` и
`python3 fixtures/serve.py --self-test` прошли. `cargo build --release --locked
--features browser` прошла и до, и после исправления раннего завершения;
на итоговой `target/release/Ramify` диагностика прошла для Wayland при
50% и XWayland при 100% (логи `target/lead-final-*.log`).

```sh
# С теми же локальными каталогами и CEF_PATH, что выше.
# Перед каждым прогоном запустите стенд заново и создайте первый раз пустой профиль.
export RAMIFY_CEF_PROFILE="$(mktemp -d "$PWD/target/cef-drag.XXXXXX")"
cargo run --locked --features browser -- --drag-smoke

# Снова перезапустите стенд, чтобы обнулить счётчики.
export RAMIFY_CEF_PROFILE="$(mktemp -d "$PWD/target/cef-drag.XXXXXX")"
env -u WAYLAND_DISPLAY cargo run --locked --features browser -- --drag-smoke --zoom-50
```

Автопроверка подаёт ввод в обработчики Ramify и ждёт **реального**
`StartDragging` CEF. Это не подмена веб-страницы и не ручной тест мышью.

| Прогон | Результат |
|---|---|
| GPUI Wayland, камера 100%, масштаб дисплея 1,25 | Две карточки отдали кадры 518×405 px, JavaScript продолжал работать независимо; позиция прокрутки источника 368, дочерней 300 |
| GPUI XWayland, камера 50%, масштаб дисплея 1,5 | Две карточки отдали кадры 621×486 px; позиции прокрутки 443 и 360 |
| Сеть и геометрия, оба запуска | До сброса — 0 запросов к целевой странице и её картинке; после — по одному, одна карточка, одна связь. Исходный документ и iframe запрошены по одному разу. Карточка создана в мировой точке `(8, 364)`, координаты завершения для CEF — `(8, 340)` |
| Отмена и остановка, оба запуска | Пять принятых жестов, пять завершений: один сброс и четыре отмены (Esc, сброс на страницу, потеря захвата в модели ввода, закрытие источника). Дочерняя страница продолжила выполнение после закрытия источника. Оба браузера подтвердили закрытие до остановки CEF |

В прогонах builder у обоих процессов страниц подтверждены отдельные
пространства имён и собственный фильтр системных вызовов (seccomp);
потомков после выхода не осталось. Lead повторил оба диагностических
прогона и получил те же результаты по кадрам, графу, HTTP и завершению.
CEF использует X11/XWayland, даже когда окно GPUI работает на Wayland.

Повторная проверка после исправления: раннее закрытие окна во время
удержания ссылки теперь штатно завершает CEF и возвращает код `1`, а
законченная диагностика и обычное закрытие окна — `0`. При закрытии
источника через CEF принятый жест завершается в `DoClose` до
`OnBeforeClose`; дочерняя страница продолжает работу. Сценарий раннего
закрытия проверил builder адресным сообщением тестовому окну на XWayland;
Lead повторил успешную диагностику на Wayland при 50%.

**Следующий шаг:** ручной прогон мышью с проверкой линии, контура, потери
фокуса и сохранения введённого текста. Не проверены нативный Wayland в
самом CEF, IME и перенос между мониторами. Пока ручная приёмка M1 не
завершена, M2 не начинать. Оценку сроков дать после приёмки.

## Остальные этапы

| Этап | Статус |
|---|---|
| M1 · Интеграция GPUI и CEF | Диагностика прошла; ручная приёмка открыта |
| M2 · Холст | Ожидает M1 |
| M3 · MVP | Ожидает |
| M4 · Полный интерфейс | Ожидает |
| M5 · Нагрузка | Ожидает |
| M6 · Поставка | Ожидает |
