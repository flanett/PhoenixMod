# PhoenixMod

> Автономный Rust-мод и локальный сетевой мост для **Discord Phoenix** (нативный Rust/GPUI клиент Discord).

**Telegram-канал (обновления и поддержка):** https://t.me/flanett_dev

Один исполняемый файл `phoenix_mod.exe` (~18 MB RAM, 0% CPU в простое) без патча `Discord.exe`, без `.bat`/`.cmd` скриптов и без мигающих окон консоли. Работает напрямую из коробки (через встроенный DoH-резолв) или через твой HTTP-прокси.

---

## Плагины (12 шт., все включаются на лету в GUI)

| Плагин | Описание |
|---|---|
| **FakeNitro** | Отправка внешних и анимированных эмодзи/стикеров через CDN + локальная разблокировка пикера |
| **MessageLogger** | Полная хронология правок (`Изменил #1`, `#2`...) + удалённые сообщения в красном embed с автором, временем и вложениями + запись в `deleted_messages.jsonl` + удаление по родной кнопке / `!clearlog` |
| **ShowMeYourName** | Показывает `(@username)` рядом с отображаемым и серверным ником (в чатах, ответах, профилях и списке участников) |
| **ReadableRoleColors** | Сохраняет цветные роли, а нечитаемые чёрные/тёмные роли (`luma < 55`) на тёмной теме автоматически делает белыми |
| **ShowHiddenChannels** | Открывает скрытые от аккаунта каналы с замочком `🔒` (`нет-доступа`); закрытые войсы не кликабельны и показывают сидящих в них людей; в закрытых чатах локальная карточка `🔒 Нет доступа` вместо `403` |
| **NoTrack** | Блокирует телеметрию Discord (`/science`, `/metrics`, `/sentry`, `/track`) |
| **SilentTyping** | Скрывает статус «печатает...» |
| **NoReplyMention** | Выключает авто-пинг при ответе на сообщение по умолчанию |
| **FixEmbeds** | Автозамена ссылок для нормального превью видео (`x.com`/`twitter.com` → `fxtwitter.com`, `tiktok.com` → `vxtiktok.com`, `instagram.com` → `ddinstagram.com`, `reddit.com` → `rxddit.com`) |
| **ClearURLs** | Вырезает трекеры (`utm_*`, `si`, `igsh`, `fbclid`, `gclid`, `yclid` и т.д.) из отправляемых ссылок |
| **RelationshipNotifier** | Windows-уведомление + лог `relationships.jsonl`, если кто-то удалил из друзей, кикнул/забанил с сервера или удалил из группы |
| **AnonymiseFileNames** | Рандомит имена загружаемых файлов и скриншотов с сохранением расширения (`.png`, `.mp4`, `.zip`...) |

---

## Установка (Windows 10 / 11 x64)

### Требования
- Установленный **Discord Phoenix** (`%LOCALAPPDATA%\Discord\phoenix-*\Discord.exe`).
- Свободный локальный порт `443` (не должен быть занят локальным nginx/Apache/IIS).

### Пошаговая установка (без батников)

1. Перейди во вкладку **[Releases](../../releases)** и скачай `phoenix_mod.exe`.
2. Положи `phoenix_mod.exe` в постоянную папку, например `D:\PhoenixMod\phoenix_mod.exe` (не запускай из `Загрузок`, если потом удалишь файл — автозагрузка ссылается на путь к `.exe`).
3. Запусти `phoenix_mod.exe` двойным кликом:
   - **Шаг 1 (один раз):** Windows покажет окно установки сертификата **`PhoenixMod Local Root CA`** в `CurrentUser\Root` — нажми **«Да»**. Сертификат генерируется локально на твоём ПК, приватный ключ никуда не уходит.
   - **Шаг 2 (один раз):** появится запрос **UAC (права администратора)** для добавления 2 строк в `C:\Windows\System32\drivers\etc\hosts`:
     ```text
     127.0.0.1 discord.com # phoenix_mod
     127.0.0.1 gateway.discord.gg # phoenix_mod
     ```
     Нажми **«Да»**.
   - **Шаг 3 (автоматически):** `phoenix_mod.exe` создаст ярлык **`PhoenixMod`** на рабочем столе, пропишет страховку очистки `hosts` при входе (`--cleanup-only`), запустит Discord Phoenix с `RUST_LOG=error` и свернётся в трей.
4. **Раздельный запуск:**
   - **Обычный ярлык Discord** → открывает чистый Discord Phoenix без мода.
   - **Ярлык `PhoenixMod`** → запускает Discord Phoenix через мод; при полном закрытии Discord (или нажатии «Выход» в трее) мод сам откатывает `hosts` + `ProxyOverride` и выходит.

---

## Управление и GUI-настройки

- **Открыть настройки (GUI):** кликни **ЛКМ** по фиолетовому значку в трее (около часов) или кликни по ярлыку **`PhoenixMod`** на рабочем столе, когда мод уже запущен (адрес: `http://127.0.0.1:18899`).
- Все 12 плагинов переключаются тумблерами и сохраняются в `config.toml` сразу.
  - Большинство плагинов (`FakeNitro`, `MessageLogger`, `SilentTyping`, `NoReplyMention`, `FixEmbeds`, `ClearURLs`, `AnonymiseFileNames`, `NoTrack`) работают **мгновенно без перезапуска**.
  - Для `ShowHiddenChannels` и `ReadableRoleColors` нажми кнопку **«Перезапустить Discord»** внизу окна.
- **Очистка логов удалённых в чате:**
  - Клик по родной кнопке **«Удалить»** у залогированного сообщения убирает его из чата локально.
  - Напиши `!clearlog` в любой чат (в Discord команда не уходит) — очистит залогированные удаления в этом канале.

---

## Работа с VPN / прокси

- **Без прокси / системный TUN VPN (WireGuard, Amnezia, v2ray TUN):** оставь поле **Upstream Proxy** пустым. `phoenix_mod` сам резолвит реальные IP `discord.com` и `gateway.discord.gg` через DNS-over-HTTPS (`1.1.1.1` / `8.8.8.8`) в обход `hosts`.
- **Локальный HTTP-прокси (v2rayN, Nekoray, Clash и др.):** впиши адрес прокси в GUI в поле **Upstream Proxy** (например `http://127.0.0.1:7890`) и перезапусти `phoenix_mod`. Системный `ProxyServer` Windows при этом не перезаписывается — в `ProxyOverride` добавляются только `discord.com` и `gateway.discord.gg`.

---

## Полное удаление и откат

1. Открой трей (ПКМ по иконке) или GUI → нажми **«Полный откат и выход»**.
   *(Либо запусти из терминала: `phoenix_mod.exe --uninstall`)*
2. Мод автоматически:
   - уберёт себя из автозагрузки Windows,
   - удалит ярлык `PhoenixMod.lnk` с рабочего стола,
   - очистит `discord.com;gateway.discord.gg` из `ProxyOverride`,
   - удалит 2 строки `# phoenix_mod` из `hosts` и выполнит `ipconfig /flushdns`.
3. При желании удали сертификат `PhoenixMod Local Root CA` через `certmgr.msc` → Доверенные корневые центры сертификации, и удали папку `D:\PhoenixMod`.

---

## Сборка из исходников

Нужен [Rust](https://rustup.rs/) (toolchain `x86_64-pc-windows-msvc`):

```powershell
git clone https://github.com/flanett1213-pixel/PhoenixMod.git
cd PhoenixMod
cargo build --release
```

Готовый автономный бинарник появится в `target\release\phoenix_mod.exe`.

### CLI-флаги
- `phoenix_mod.exe` — обычный запуск (настройка + трей + запуск Discord Phoenix; если уже запущен — открывает GUI).
- `phoenix_mod.exe --autostart` — тихий фоновый старт в трей без автозапуска Discord (используется автозагрузкой Windows).
- `phoenix_mod.exe --no-launch` — старт прокси и трея без перезапуска Discord.
- `phoenix_mod.exe --uninstall` — полный откат изменений системы и выход.

---

## Частые вопросы (FAQ)

- **Windows SmartScreen / антивирус ругается на `.exe`** — бинарник не подписан коммерческим сертификатом. Можно собрать самому из открытых исходников командой `cargo build --release` выше и сверить код.
- **Где лежат логи удалённых сообщений и событий?** — в той же папке рядом с `phoenix_mod.exe`: `deleted_messages.jsonl` и `relationships.jsonl` (открываются кнопками в GUI или трее).
- **Почему скрытые каналы называются `нет-доступа`?** — Discord внедрил серверную обфускацию (`CHANNEL_OBFUSCATED`), затирая настоящие имена закрытых каналов до отправки в сеть; ни один мод (включая Vencord) не может получить их с сервера.

---

## Архитектура

```text
Discord Phoenix (Rust/GPUI)
  │  hosts: discord.com / gateway.discord.gg -> 127.0.0.1:443
  ▼
phoenix_mod.exe (127.0.0.1:443 SNI TLS + zstd/zlib Gateway + REST)
  ├── 12 плагинов (hot-reload config.toml + GUI на 127.0.0.1:18899)
  └── upstream -> напрямую (DoH 1.1.1.1 / 8.8.8.8) или через upstream_proxy
```

> **Disclaimer:** Клиентские модификации нарушают Terms of Service Discord. Используй на свой страх и риск. Лицензия: [MIT](LICENSE).
