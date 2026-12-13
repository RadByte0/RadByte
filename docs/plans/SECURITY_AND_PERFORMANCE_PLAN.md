# RadByte — великий план hardening + performance

> **Статус:** план аудиту, код за ним ще не змінено.
> **Дата складання:** 2026-12-13. **Baseline:** `main` @ `7ad1355` (`v0.16.18`).
> **Джерела:** 5 perf/comms-агентів (RadProxy deep, RadCore/RadServer, RadVersions/v26_3,
> наскрізний concurrency/allocations, коміти+білд/CI) і 4 security-агенти
> (мережа/автентифікація/крипта, WASM/FFI/auto-update, supply-chain/CI/секрети,
> парсинг/DoS/ігрові експлойти). Усі file:line звірено читанням коду на baseline.

## Як користуватися цим планом

1. Робота йде **фазами по порядку** всередині фази — пункти впорядковано за
   «ризик/ефект ÷ зусилля», а не за крейтами.
2. Кожен пункт — чекбокс. Перед початком пункту прочитати його **Acceptance**
   і **Верифікацію**; після виконання — позначити `[x]` і дописати дату + коміт.
3. **Один пункт = один маленький коміт** (або група тісно пов'язаних пунктів однієї
   фази одним PR із розбивкою в тілі). Мега-коміти на кшталт `22f409b` (63 файли)
   запречено цим планом: історія показала, що вони ховають регресії
   (баг `DefaultHasher` у retry-matching доїхав до релізу 0.16.17).
4. Perf-пункти **не починати без бенчу** (Фаза 0): у тілі коміту — before/after цифри.
5. Worldgen-пункти — лише з oracle A/B (ідентичність виходу на фіксованих сідах).
6. `panic = "unwind"` (`Cargo.toml:55`) **не змінювати**: на ньому тримається
   `catch_unwind`-ізоляція RadON-плагінів і FFI-кордон.
7. Якщо пункт виявився хибним/неактуальним — не видаляти, а позначити
   `[-] N/A: причина + посилання на код/коміт`.

## Прогрес

- **2026-12-13 — Хвиля 1 (Фаза 1) виконана:** пункти 1.1, 1.2, 1.3, 1.4, 1.5, 1.6,
  1.7, 1.8, 1.9, 1.10, 2.1, 2.2, 2.3, 3.5, 6.8; частково 5.2
  (datapack + profile_cache; читання в `v26_3/net/mod.rs` — ще попереду).
  Верифікація хвилі: `rad-proxy` 80 passed, `rad-limbo` 15 passed,
  `rad-core` (+doctests) ok, `rad-server` 10 passed, `rad-version-26-3 --lib` 416 passed.
  Залишки хвилі 1 (перенесені у відповідні фази): SetBlock loaded-chunk
  перевірка — на боці `net/mod.rs`. Перевірено й **не** чіпано: `setup_ui.rs`
  пише дефолт саме RadProxy (публічний слухач — коректно), треканий
  `RadVersions/v26_3/server.toml` — свідомий конфіг релізної історії.
- **2026-12-13 — Хвиля 2 виконана:** пункти 0.1, 0.2, 0.3, 0.5 (бенчі + baseline),
  2.5, 2.6, 2.7, 2.8, 2.9, 2.11 (Query; metrics-token — попереду), 2.13, 7.8,
  3.1 (interim: per-radon opt-in), 3.7, 3.9, 3.10, 4.6 (permissions/SHA/Dependabot;
  bench.yml SHA — за бенч-агентом), 4.7 (`parking_lot 0.12`, workspace-deps;
  `deny.toml` створено, але неверифікований — потрібен перший `cargo deny check`),
  6.5, 6.6 (включно з `play/containers.rs` при інтеграції), 6.7 (summon-кап).
  Верифікація хвилі: `rad-version-26-3 --lib` 427 passed, `rad-proxy` 93,
  `rad-limbo` 16, `rad-core` 111, `rad-server`/`rad-api`/`radon-abi` ok,
  clippy `--workspace --all-targets` чистий.
  Залишки хвилі 2: metrics без auth у Limbo/Server (лише попередження — фаза 2.11
  частково); `RadCore/src/logic_reload.rs` виклики без catch_unwind на боці хоста
  (3.7 покриває експорти модуля); allowlist радонів (4.4 remainder); підпис релізів (4.1).
- **2026-12-13 — Хвиля 3 виконана:** пункти 5.1 (density Arc+бюджети; datapack
  із реальним ванільним JAR не вимірювався — ліміти підібрано за масштабом),
  5.3 (Anvil append-before-header), 5.4 (autosave encode у spawn_blocking;
  eviction-індекс O(log N), encode-out-of-lock — deferred-eviction follow-up),
  6.1 (movement token-bucket + vertical survival bucket; відомі компроміси:
  bubble-columns/elytra-ascent у survival тепер rubber-band'ятимуться),
  6.2 (mode reach eye→AABB + look + LOS-семплювання; свідомо НЕ строгий
  crosshair-raycast — задокументовано в коді), 2.4/6.4 (rate buckets),
  6.3 (fair floor + droppable; мігровано лише tick pending-chunk шлях,
  стрімерні send_wait — follow-up із retain-on-drop).
  Інтеграційно виправлено fall-damage e2e стейджинг (teleport-stage +
  20 Hz спуск 10 бл/с) — старий стейджинг сланями +5/450 мс несумісний із 6.1.
  Верифікація хвилі: `rad-version-26-3 --lib` 445 passed, `rad-proxy` 96,
  `rad-version` (common) ok, clippy `--workspace --all-targets` чистий.
- **2026-12-13 — Хвиля 4 виконана:** пункти 5.5, 7.1, 7.2, 7.3, 7.7, 8.1, 8.3,
  8.4, 8.6, 8.7, 8.8, 8.9 (compression default 256; seeded-колонка
  53,829 → 886 байтів у синтетиці; writer-reframing дизайн),
  8.10 (packet cache у WorldState: ключі за ревізіями+dirty+light-hash,
  512 записів/32 MiB; join/respawn шляхи кешу не мають — follow-up),
  8.11 (single peek + dirty-segment прямі записи; peek benches −29…53%),
  8.12 (streaming compressor без temp-body), 8.20, 8.22.
  Верифікація хвилі: `rad-version-26-3 --lib` 458 passed, `rad-proxy` 99,
  `rad-core` 114, common/limbo/server ok, clippy чистий, бенчі компілюються.
  Залишки: 5.2 читання в `net/mod.rs` (playerdata/level.dat/legacy без капів),
  deferred-eviction encode-out-of-lock (5.4), streamer droppable-міграція (6.3),
  metrics-token (2.11), 8.10 для join/respawn шляхів.
- **2026-12-13 — Хвиля 5 виконана:** пункти 3.2 (fallback: wasmi 0.40 не має
  epoch interruption — кооперативний wall-clock дедлайн), 3.3 (capabilities
  із legacy-міграційним дефолтом), 5.2 (капи в net/mod; level.dat/recipe-loader
  лишилися), 7.5 (bounded PlayerControl 64 + Arc<str>), 8.5 (Arc<ChunkColumn>),
  8.13 (FlatCache snap div_euclid + off-lock; Cache2D свідомо лишено як є),
  8.14 (spatial buckets + dropped buckets; знайдено й виправлено stale-bucket баг),
  8.15 (spawn_blocking extras/generation; header-кеш регіонів),
  8.16 (join снапшоти, recipes Arc, move broadcast view-distance),
  8.17 (probe-гейти), 8.18 (linker-once на сервері; пул свідомо відхилено —
  ізоляція гостя), 8.19 (thread-local scratch; climate reuse відхилено
  з доказом), 9.2 (legacy pending шлях перебудовано на snapshot-encode;
  продуцентів у проді немає), 9.4 (RadCore wasm_host), 9.6 (мертву
  інфраструктуру видалено), 9.8 (mimalloc у DLL після FFI-аудиту),
  10.1 (restart-MOTD і limbo-ескалацію підключено; dead config — warn-on-load),
  10.2 (hold bound 15–25 с + queue control), 10.3 (ProbeOutcome fail-closed),
  10.7, 11.1/11.2 (fuzz-регресії: ~10k мутацій, панік не знайдено),
  2.11 (metrics_token Bearer), 4.5 (eggs: sha256sum звірка + валідація тегу).
  Інтеграційно: оживлено осиротілий `anvil/tests.rs` (9 тестів, synthetic
  provider замість видаленого mc777), `cargo deny check` доведено до зеленого
  й додано в CI (знайдено й виправлено: yanked serde 1.0.229→230,
  serde_json адвізорі →1.0.157, pin-project-lite yanked →0.2.19,
  rsa 0.9→0.10 Marvin RUSTSEC-2023-0071; url RUSTSEC-2026-0592 — обґрунтований
  ignore до підняття тулчейну).
  **Свідомо відкладено (із причинами в коді/плані):** 4.1 підпис релізів
  (потрібен ключ власника — сама механіка готова до підключення),
  9.1 shard (етап 2), 9.3 DashMap, 9.5 intra-chunk parallel, 9.7 auto_update
  уніфікація, 9.9 lto=fat експеримент, 7.4 глобальний бюджет density-кешів,
  deferred-eviction encode (5.4), streamer droppable-міграція (6.3),
  join/respawn packet-кеш (8.10), 8.15 join-path spawn_blocking (2 рядки
  у play/mod.rs), 10.4 дедуп hot-upgrade експорту, eggs digest-пін образу.

- **2026-12-13 — Хвиля 6 (pre-push bugfix + hardening) виконана:** A1 per-region
  lock + header-cache інвалідація; A2 DimensionId у packet-cache ключі +
  інвалідація при eviction; A3 UB у CompressionWriter (advance_mut slice-first,
  remaining_mut=MAX, put_bytes>512 тест), clamp у peek, vtable raw-pointer reads;
  A4 FlatCache div_euclid ключ (без зміни паритетності); A5 eggs sha256-фікс
  (mv після перевірки) + блок `..`; A6 \0asm magic, 4-байтове читання, sidecar
  кап 4096, anti-downgrade у manual stage, is_newer у verify_pre_staged;
  A7 ProbeKind ключ; A8 reach-before-world у UseItemOn; B9 proxy хвости
  (glist/PlayerList фільтри, Kick force-retry, hold Disconnect причини,
  per-addr restarting, HAProxy loopback-чек, 0600 конфіги, resume handshake,
  metrics header drain + case-insensitive auth); B10 wasmi proposals off,
  deadline trap, state_id reject, SetBlock loaded-only, metrics_token
  у v26_3/Limbo + Limbo status кеш, bench.yml SHA-пін, self-loop шаблону,
  deny чистка. Інтеграційно: оживлено anvil/tests.rs, rsa 0.10,
  cargo deny доведено до зеленого й додано в CI.
  Верифікація хвилі — фінальні прогони нижче у звіті (fmt/clippy -D/test/deny/bench).

**Легенда зусиль:** S — години, M — дні, L — тижні/багато зміни.
**Верифікація скорочено:** `cargo test -p <crate>`, `cargo clippy --workspace --all-targets`,
повний прогін — тими ж командами, що в CI.

**Моделі атакерів (для security-пунктів):**
(a) неавтентифікований remote TCP; (b) автентифікований cheat-гравець;
(c) шкідливий world/datapack файл; (d) скомпрометований backend;
(e) шкідливий third-party `.wasm`/`.radon`; (f) MITM/компрометація release-каналу.
Локальний запис у каталог бінарника — поза моделлю (це вже RCE в процесі хоста).

---

## Фаза 0 — Вимірювання і запобіжники (передуватиме всім perf-пунктам)

- [ ] **0.1 Criterion-бенчі RadVersions/v26_3** [M]
  `generate_chunk` (flat / seeded / datapack), `to_packet_with_tables_and_neighbors_dim`
  (чистих + dirty колонок), `tick_in_area` (~100 мобів), sim `step_in_area`.
  *Acceptance:* `RadVersions/v26_3/benches/` існує; базовий JSON у CI-артефактах.
- [ ] **0.2 Criterion-бенч RadProxy play-шляху** [M]
  move/chat/plugin forwarding, chunk-passthrough, compression on/off, encrypted on/off.
  *Acceptance:* ловить регресії пунктів 8.2/8.3/8.5; `#[ignore]` load-тест
  `proxy/tests.rs:2562-2620` лишається як smoke.
- [ ] **0.3 Оновити бенч-воркфлоу** [S]
  `bench.yml`: запинений тулчейн `1.100` (зараз плаває `stable`, рядок 15),
  зберігати baseline-JSON артефактом, не запускати окрему компіляцію (комбінувати з CI).
- [ ] **0.4 `cargo audit` + `cargo deny` у CI** [S]
  Зараз не встановлено ні локально, ні в CI; `deny.toml` відсутній.
  *Acceptance:* CI падає на відомих RUSTSEC; дублі версій (rand ×3, base64 ×2,
  hashbrown ×2, syn 2+3) — у банлист або явний allowlist із коментарем.
  (Див. також 4.6 — Dependabot.)
- [ ] **0.5 Оновити `docs/PERFORMANCE_BASELINE.md`** [S]
  Документ описує профіль `v0.6.0` (`opt-level="s", lto="fat", panic="abort"`),
  актуальний — `opt-level=3, lto="thin", panic="unwind"` (`Cargo.toml:51-56`).
  Переписати під поточний профіль і версію, цифри — із пунктів 0.1/0.2.
- [ ] **0.6 Security-регресійні тести (каркас)** [M]
  У кожному крейті — місце під тести з розділу 11.3; перші тести додаються разом
  із фіксами Фаз 1–3 (не окремим великим PR).

---

## Фаза 1 — Критична безпека: швидкі фікси (S–M зусиль, високий ризик закривають)

### 1.1 Offline-режим = захоплення адмінки за іменем [Critical, conditional]
- **Де:** `RadProxy/src/proxy/login.rs:127-139` (offline UUID від username,
  `is_admin` = username ∈ `admins`), адмін-команди `proxy/play.rs:613-617,763-932`;
  бекенд-дефолти `RadVersions/v26_3/src/config/mod.rs:343,347` +
  `net/login.rs:165-169` (offline UUID від імені) + perm 4 за ім'ям;
  `RadLimbo/src/config/mod.rs:130-134`.
- **Сценарій (a):** `online_mode=false` на публічному порту → LoginStart із відомим
  ніком адміна (ніки публічні) → повний контроль (`/ban-ip`, `/whitelist off`).
- **Фікс:** fail-closed старт: `online_mode=false` + непорожні `admins` +
  не-loopback bind → hard error, якщо немає явного прапора усвідомлення ризику;
  бекендам із `forwarding_mode=None` + не-loopback bind — попередження на старті
  (а 1.5 міняє дефолти). Документувати: «порти бекендів ніколи не публічні».
- **Acceptance:** тест — старт із такою конфігурацією падає/вимагає прапор;
  логін під чужим адмін-ніком у offline небезпечно-конфігурації неможливий.

### 1.2 `backend_privileged_actions`: live-читання + дефолт `false` [High]
- **Де:** stale-снапшот `proxy/login.rs:313-316,437-458` → `play.rs:1460-1463`
  читає конфіг сесії; дефолт `config/mod.rs:540` = `true`.
- **Суть:** відкликання (`=false` + reload) **не діє на живі сесії** — скомпрометований
  бекенд (d) і далі кікає/форвардить/розсилає. Команди адміна при цьому читають live-конфіг
  (`play.rs:615`) — неконсистентно.
- **Фікс:** `dispatch_bungee_request` бере `state.current_config()` на кожен запит
  (або refresh `Arc<ProxyConfig>` за `config_epoch` на батч у
  `proxy_with_server_switch`); дефолт `true → false` (serde + код + шаблон).
- **Acceptance:** тест mid-session: перемикання `false` під час живого з'єднання
  одразу блокує `KickPlayer`/`ConnectOther` від бекенда. Заодно — 2.4.

### 1.3 RadServer startup-апдейт DLL — верифікація [High] (model f)
- **Де:** `RadServer/src/auto_update.rs:109-126` скачує нативну бібліотеку напряму
  в `lib_path`, хешує щойно завантажене **у себе** і пише хеш у маніфест;
  RadAPI `:140-151` — `download_stream_to_file` без верифікації взагалі.
- **Суть:** наступна «верифікація» порівняє DLL із маніфестом, який щойно написав
  атакуючий канал. Жодного `verify_staged_binary_checksum` тут немає (у Proxy є — `api_runtime.rs:58`).
- **Фікс:** staging-файл → `verify_staged_binary_checksum` → rename (патерн Proxy);
  порожній хеш у маніфесті = не пропускати (`:481-484` зараз мовчки пропускає).
- **Acceptance:** підмінений ассет без валідного sidecar не встановлюється;
  тест із фейковим сервером/файлом.

### 1.4 Auto-update: fail-closed навіть до підписів [High] (model f)
- **Де:** `RadCore/src/app/auto_update.rs:1463-1531` — відсутній/непарсабельний sidecar
  → `warn!` + `Ok(())` (`:1484-1489`); ручний шлях `:1401-1420` пропускає верифікацію,
  але pre-staged бінар усе одно застосовує.
- **Фікс (проміжний, до 4.1):** немає sidecar → hard fail; усі apply-шляхи проходять
  єдиний fail-closed `verify_pre_staged` (патерн уже є в RadProxy `main.rs:592-611,709-713`;
  підключити в RadLimbo `main.rs:203-206,297` і RadServer через `run_manual_launcher_update`).
  Повторно верифікувати на момент apply, не лише staging (magic на staging — `:780-784`,
  на apply немає — `:908-945`).
- **Acceptance:** видалений sidecar / підмінений `exe.new` → відмова застосування, тест.

### 1.5 Вирівняти дефолти шаблонів і коду [High]
- **Де:** `config/templates/radproxy.toml:12` `online_mode=false` і
  `config/templates/RadProxy/rad.properties:7` `online-mode=false` (кодовий дефолт `true` —
  `config/mod.rs:502`); кодові дефолти бекендів `0.0.0.0` (`v26_3/config/mod.rs:343`,
  `RadLimbo/config/mod.rs:130`) проти шаблонного `127.0.0.1`; яйця `deploy/egg-*.json`
  примусово `server-ip=0.0.0.0` (див. 4.5); шаблонний backend RadProxy → `0.0.0.0:25565`
  (сам проксі, `radproxy.toml:30-32`) — суперечливий.
- **Фікс:** шаблони `online_mode=true`; кодові дефолти бекендів — loopback bind;
  `forwarding_mode=None` + не-loopback → попередження при старті; шаблони й код
  привести до одного значення, додати відсутній ключ `backend_privileged_actions`
  (код пише його в конфіг — `config/mod.rs:1219,1708`, у шаблоні немає).
- **Acceptance:** свіжий старт із шаблону = безпечна конфігурація; grep-тест
  «шаблон ⊇ ключів, які пише код».

### 1.6 Секрети не в git і не в world-readable [Med]
- **Де:** `.gitignore` **не покриває** `.env`, `*.pem`, `*.key`, `rad.properties`,
  `radproxy.toml`, `ops.json` (`git check-ignore` — NOT IGNORED); конфіги з
  `forwarding_secret`/`discord_webhook_url` пишуться `File::create` з umask-0644
  (`RadProxy/src/config/mod.rs:1442-1454`; `0o600` уже вміє `forwarding_secret_file` `:2225-2243`).
- **Фікс:** доповнити `.gitignore` (`.env*`, `*.pem`, `*.key`, `*.p12`, `rad.properties`,
  `radproxy.toml`, `radserver.toml`, `radlimbo.toml`, `ops.json`, `whitelist.json`);
  писати конфіги з секретами `0600` на unix; у доках рекомендувати
  `forwarding_secret_file` замість inline-секрету.
- **Acceptance:** `git check-ignore` на всі перелічені; файл конфігу після запиту — `0600`.

### 1.7 AB-BA deadlock у `save_all` [High, availability]
- **Де:** `RadVersions/v26_3/src/net/mod.rs:1428-1431`
  (`containers.read → furnaces.read → world_sim.read → world.write`) проти
  `net/tick.rs:462-463`, `net/play/mod.rs:1408-1415`, `play/use_item_on.rs:890-907`
  (`world.write → world_sim.write`).
- **Суть:** взаємне блокування autosave-тіка і play-тасків під час ламання/ставлення
  блоків у вікно autosave → сервер зависає назавжди. Тригер (b) статистично виграється.
- **Фікс:** у `save_all` не тримати `sim`-guard під час взяття `world`
  (clone snapshot → drop → write), або зафіксувати глобальний порядок `world → sim`
  скрізь; додати тест на конкурентний save+block-edit.
- **Acceptance:** lock-order-тест/стрес проходить; грепом підтверджено єдиний порядок.

### 1.8 Дюп предметів через часткове вставлення [High] (model b)
- **Де:** `gameplay/inventory/mod.rs:1558-1581,2137-2169,2171-2205,2207-2235` —
  pass 1 мутаційно доливає часткові стеки, pass 2 шукає порожній слот; при невдачі
  повертається `false`, але предмети вже в інвентарі, а викликачі (`:436,1163,1198,1224,1282,1302,1462`)
  джерело не зменшують → скопійовано. Див. також 7.8 (перф-троєкопия при підборі).
- **Фікс:** як уже зроблено в безпечному `insert_item_stack:1718-1768` — перевірка
  повної вміщуваності до мутацій, або повернення фактично вставленої кількості
  і зменшення джерела на неї. Уніфікувати всі шляхи до безпечного варіанта.
- **Acceptance:** тест «повний інвентар часткових стеків + shift-click» — кількість
  предметів у світі незмінна.

### 1.9 Datapack: капи розпакування (тимчасовий щит до 5.1) [High] (model c)
- **Де:** `world/vanilla/datapack.rs:283-298` (`read_to_end` без капу),
  `:418,444` (цілий JAR у пам'ять), `:422-442` (кожен файл каталогу цілком),
  structure-NBT gzip `:213-216`; `octave_count` із JSON без клампу (`datapack.rs:90-100`).
- **Фікс (мінімум):** `take(MAX+1)` на кожне розпакування + перевірка стиснутого
  розміру до читання; капи: розмір JAR, сумарний розпакований обсяг, кількість записів;
  `octave_count ≤ 32`. Повний фікс експоненційного графа — 5.1.
- **Acceptance:** zip-бомба фікстурою → контрольована помилка, не OOM.

### 1.10 WASM server-гість: бюджет дій [High] (model e)
- **Де:** `RadVersions/v26_3/src/radon/mod.rs:130-200` — `rad_set_block`/`rad_broadcast_chat`
  лише пушать у `Vec` без ліміту; виконуються дорогі операції хоста
  (`net/mod.rs:679-720`, завантаження/генерація чанку за довільними координатами).
  Fuel тарифікує лише інструкції гостя.
- **Фікс:** ліміт дій на виклик (≤64), заборона SetBlock у незавантажені чанки
  поза областю гравця, тарифікація/бюджет host-роботи; валідація координат і state.
- **Acceptance:** гість-фікстура з циклом `rad_set_block` впирається в ліміт;
  host-час хука обмежений.

---

## Фаза 2 — Мережа, автентифікація, протокол

### 2.1 RadLimbo: ліміти з'єднань і `max_players` [High] (model a)
- **Де:** `RadLimbo/src/main.rs:342-349` (`tokio::spawn` без семафора),
  `net/mod.rs:276` (режим `None` довіряє клієнтському UUID — на відміну від RadServer),
  `max_players` у `handle_login_and_play` не перевіряється, `run_play:487` безумовно `fetch_add`.
- **Фікс:** семафор за зразком RadProxy (`main.rs:538`), атомарний claim слота
  (як `try_register_player`), `None` + публічний bind → попередження; UUID у `None`
  виводити з username як у RadServer, не брати з пакета.
- **Acceptance:** flood-тест — кількість тасок обмежена; 1001-й логін відхилено.

### 2.2 Неповний гейт Bungee-привілеїв [Med] (model d)
- **Де:** класифікація `proxy/plugin_msg.rs:90-99`; поза гейтом: `Message` довільному
  гравцю (`play.rs:1529-1539`), `PlayerList`/`ALL` (`:1509-1519`), `UuidOther`
  (`:1553-1562`), `ServerIp` (внутрішні IP:порти бекендів, `:1563-1573`).
- **Фікс:** `Message`/`UuidOther` обмежити власними гравцями сесії; `PlayerList ALL`,
  `ServerIp`, `UuidOther` — у privileged-список (разом із 1.2).
- **Acceptance:** тести: бекенд A не може написати гравцю бекенда B при `false`.

### 2.3 Початковий `LoginStart` на бекенд — verified identity [Med] (model b→backend)
- **Де:** `RadProxy/src/proxy/login.rs:383-392` — replay кодує клієнтський пакет
  (`encode_packet(&login)`), identity фігурує лише в switch-шляху (`:1443-1446`).
  Сторонні бекенди, що довіряють `LoginStart.player_uuid`, отримають підроблений UUID
  від мод-клієнта під своїм Mojang-акаунтом.
- **Фікс:** завжди слати `LoginStart{identity.username, identity.uuid}`.
- **Acceptance:** тест — поле UUID на бекенді дорівнює verified identity у обох шляхах.

### 2.4 Per-session rate limit у Play [Med] (models a/b)
- **Де:** проксі `proxy/play.rs:368-568` (батчі без token bucket); сервер
  `net/play/mod.rs:740-822` (кожен movement синхронно), `:1989-2007` (чат 256 симв.
  → broadcast + radon-dispatch без кулдауну), `:2022-2062` (команди/suggestions без ліміту
  при протокольних 32767 символах чату — `RadCore/.../types.rs:12,261-265`).
- **Фікс:** per-connection token bucket (packets/s + bytes/s) у проксі та/або сервері;
  окремий кулдаун чату; серверний чат клампити до ванільних 256 символів.
  Детальніше ігрову частину — 6.4/6.6.
- **Acceptance:** флуд-тест: понад ліміт — дропи/кік із логуванням, інші гравці не страждають.

### 2.5 Mojang `hasJoined`-клієнт: redirect і body cap [Med-Low]
- **Де:** `RadProxy/src/proxy/auth.rs:96-150`, `Client::new()` (`proxy/mod.rs:228`) —
  дефолтна redirect-політика (до 10, можливий downgrade), тіло `resp.json()` без капу розміру.
- **Фікс:** `Client::builder().redirect(Policy::none()).connect_timeout(..).timeout(..)`,
  читати тіло через `take(64 KiB)`. (TLS/rustls і верифікація сертифікатів уже коректні.)
- **Acceptance:** redirect на внутрішню адресу відхиляється; гігантське тіло ріжеться.

### 2.6 HAProxy spoofing і IPv6 /64 [Med] (model a)
- **Де:** `proxy/mod.rs:1127-1171` — `haproxy_allow_untrusted` дозволяє довільний src IP
  (обхід банів, per-IP лімітів, отруєння forwarded IP); IPv6 агрегується лише у mapped-формі
  (`config/mod.rs:1542-1547`, `net/filter.rs:66-67`) — ротація в /64 обходить ліміти.
- **Фікс:** hard error на `haproxy_allow_untrusted && bind unspecified`;
  subnet-агрегація IPv6 (/64) у фільтрі та банах.
- **Acceptance:** тести spoofed PROXY-header без довіри відхиляється; /64-ротація лімітується.

### 2.7 Duplicate-login kick-DoS [Low-Med]
- **Де:** `proxy/login.rs:247-281` — цикл 12 с (`sleep 25ms`), `kick_existing` на 2-й спробі;
  тримає IP-guard і семафор. Polling → замінити на `watch`/`Notify` заодно (перф 8.11).
- **Фікс:** коротший дедлайн + backoff + cooldown на ім'я (особливо в offline).
- **Acceptance:** повторні логіни під чужим ім'ям не кікають жертву без повного проходу auth.

### 2.8 Constant-time порівняння і RSA-помилки [Low]
- **Де:** `login.rs:1827-1834` — різні повідомлення (`Invalid verify token` / `mismatch` /
  `Invalid shared secret`) і `!=` на токені; BungeeGuard-токени `==`
  (`v26_3/net/login.rs:289-292`, `RadLimbo/net/mod.rs:324-327`). Good: HMAC — `verify_slice`
  (`forwarding.rs:87`).
- **Фікс:** єдине generic-повідомлення для всіх RSA-фейлів; секрети порівнювати
  constant-time (`subtle` або `verify_slice`-патерн); перевірити blinding у `rsa 0.9.10`.
- **Acceptance:** тести невідрізнюваності помилок; grep — немає `==` на секретах.

### 2.9 Enumeration через disconnect-причини і списки [Low] (model a, offline)
- **Де:** різні причини відмов `proxy/login.rs:94-177`, `v26_3/net/login.rs:78-94`;
  `/glist` і список серверів без фільтра `restricted_servers` (`proxy/play.rs:1675-1711`).
- **Фікс:** уніфіковане повідомлення pre-auth відмов; списки фільтрувати за доступом гравця.
- **Acceptance:** тести на однакові відповіді для чужих імен (online-путь і так закритий Mojang першим).

### 2.10 Hot-upgrade snapshot: Windows pipe і цілісність [Med-Low, suspicious]
- **Де:** snapshot JSON без шифрування/підпису містить RSA PKCS#8 і всі cipher key+IV
  (кап 128 MiB, `proxy/upgrade.rs:98-128`); Windows — `\\.\pipe\radproxy-upgrade-<pid>-<token>`
  зі звичайними `File::open/create` (`proxy/main.rs:577-586,650-689`), токен —
  splitmix від часу/pid (`upgrade.rs:21-32`); `resume_adopted_session` довіряє snapshot
  без повторних ban/allowlist перевірок. Unix-шлях сильний: анонімний memfd, `0o600`.
- **Фікс:** явний DACL owner-only для pipe на Windows (верифікувати дефолт),
  криптостійкий токен; довгостроково — підпис snapshot per-boot ключем, що передається
  окремим fd/каналом; повторна перевірка ban/allowlist при adopt (або документувати довіру).
- **Acceptance:** на Windows — pipe недоступний іншому юзеру (тест/перевірка ACL);
  чужий snapshot відкидається.

### 2.11 Метрики без auth [Low]
- **Де:** RadProxy попереджає про non-loopback (`config/mod.rs:933-940`), RadServer/Limbo — ні;
  ендпоінти без автентифікації (`metrics/http.rs:18-66`, `v26_3/lib.rs:385-457`,
  `RadLimbo/main.rs:383-439`); GameSpy Query challenge — `secret XOR peer_port` (`main.rs:1251-1339`).
- **Фікс:** loopback-only за дефолтом у всіх трьох + попередження/відмова non-loopback без токена;
  Query — випадковий токен на клієнта (або прибрати XOR-схему).
- **Acceptance:** зовнішній доступ до метрик без токена неможливий.

### 2.12 Raw-forward стиснутих фреймів без повної валідації [Low, defense-in-depth]
- **Де:** `peek_raw_frame_id/prefix` (`RadCore/codec.rs:174-237`) надуває лише префікс;
  битий/перевищений фрейм доходить до кінцевого застосунку (RadCore-декодер його відхиляє,
  сторонні бекенди — ні). Пам'ять проксі не страждає (розмір ≤ `max_packet_size`).
- **Фікс:** опційна повна валідація для не-довірених бекендів/клієнтів (конфіг-прапор).

### 2.13 Залишковий TOCTOU бана [Info]
- **Де:** проксі recheck перед claim є (`login.rs:201-229`), але kick за новим баном
  доставляється лише після backend-connect; RadServer реєстрація (`play/mod.rs:435-449`)
  перепроверяє лише duplicate/max, не бан/whitelist — бан під час Configuration встигає зайти.
- **Фікс:** перепроверка ban/whitelist в атомарній реєстрації обох компонентів.

---

## Фаза 3 — Code-execution: WASM, RadAPI, FFI

### 3.1 Fail-closed для захисних WASM-хуків [Med] (model e)
- **Де:** Proxy помилка → `RadonAction::Continue` (`RadProxy/src/radon/mod.rs:276-284,301-311`);
  Server помилка → `Allow` (`v26_3/src/radon/mod.rs:247-270`).
- **Суть:** захисний плагін обходиться тим, хто змусить хук перевищити fuel/спровокувати trap.
- **Фікс:** конфіг-прапор fail-closed per-hook; логування причини; алерт при повторних trap.
- **Acceptance:** тест — trap у «захисному» хуку блокує дію, а не пропускає.

### 3.2 Wall-clock дедлайн і пул інстансів [Med]
- **Де:** fuel лише per-hook на свіжий Store, без часу (`RadProxy:179-210`;
  `v26_3:88-119` — сервер додатково перебудовує linker на кожен виклик);
  неавтентифікований спам handshake форсить інстанціацію на Proxy.
- **Фікс:** `tokio::time::timeout` на хук або окремий потік; thread-local пул Store/інстансів
  або кеш `TypedFunc` (заодно перф 8.9); глобальний бюджет пам'яті на паралельні хуки
  (зараз StoreLimits 16 MiB — лише per-store).
- **Acceptance:** нескінченний гість вмирає за дедлайном; handshake-flood не кладе воркери.

### 3.3 Capabilities-модель server-радонів [Med] (model e)
- **Де:** гість: довільний world-write `rad_set_block` (`v26_3/radon/mod.rs:183-200`),
  телепорт без меж світу (`:164-181`), broadcast від імені сервера (`:149-162`);
  `rad_get_config` може містити секрети → витік через deny-reason/broadcast (Info, але врахувати).
- **Фікс:** біти дозволів у маніфесті (chat / teleport / world-write окремо, за замовчуванням мінімум);
  валідація координат/стейтів; у доках — «не класти секрети в radonfigs third-party плагінів».
- **Acceptance:** гість без world-write біта не може змінити світ (тест).

### 3.4 Wasmi-конфіг: явне вимкнення пропозицій [Low, suspicious]
- **Де:** лише `cfg.consume_fuel(true)` (`RadProxy:115-117`, `v26_3:76-79`, wasmi 0.40);
  memory64/threads/multi-memory/simd не вимикаються явно — покладаються на дефолти залежності.
- **Фікс:** явні `cfg` виклики вимкнення непотрібних пропозицій у обох хостах
  (у спільному білдері — 9.4); пін тестів на відхилення таких модулів.
- **Acceptance:** модуль із multi-memory відхиляється тестом в обох хостах однаково.

### 3.5 `.wasm` без капа розміру до валідації [Low]
- **Де:** `fs::read(path)` без ліміту → `Module::new` (`RadProxy:523-525`, `v26_3:388-401`).
- **Фікс:** cap 8–32 MiB до читання (через metadata/`take`).
- **Acceptance:** великий файл відхиляється без OOM.

### 3.6 `.radon`-пакети: підпис ДО ввімкнення виконання [Info зараз / High потім]
- **Де:** Proxy `load_radon_package` (`radon/mod.rs:432-469`) лише валідує і **не виконує**;
  Server ігнорує `.radon` взагалі (лише `.wasm`); цілісність — FNV-1a
  (`RadON/abi/src/package.rs:44-51,91-105`), підпису в форматі немає;
  `materialize_payload` санітизує шлях, але в проді не викликається.
- **Фікс:** Ed25519-підпис у форматі пакета + перевірка при завантаженні — **до**
  підключення будь-якого виконання `.radon`. Зафіксувати це як блокер у коді (коментар + тест).
- **Acceptance:** тест, що `.radon` не виконується жодним шляхом, проходить;
  дизайн підпису описано в `docs/RADON_API.md`.

### 3.7 FFI: `catch_unwind` на всіх експортах [Med]
- **Де:** захищений лише `rad_version_run_server` (`v26_3/src/abi.rs:157-163`);
  колбеки tick/joined/frame/left/save/restore (`:326-479`) і виклики `logic_reload.rs`
  без захисту; релізний `panic=unwind` + `extern "C"` = abort усього хоста.
  Паніка від datapack/пакета — повна смерть процесу.
- **Фікс:** `catch_unwind` усередині кожного експорту/колбеку з поверненням
  `ERR_INTERNAL` (або `extern "C-unwind"` + перехоплення на хості); підключити
  наявний `run_isolated` із `RadON/sdk/src/lib.rs:65-71` (зараз не використовується).
- **Acceptance:** тест — паніка в гостьовому колбеку не вбиває хост.

### 3.8 FFI: `DLL_GAMEPLAY` лок не тримати крізь хост-виклики [Med]
- **Де:** guard тримається під час `host.emit_packet/disconnect`
  (`abi.rs:335-350,377-387,410-420,450-478`; `dll_gameplay.rs:191-216,362,366,539,619-643`),
  включно з save до 256 MiB під тим же локом. Реєнтрантний колбек = дедлок.
- **Фікс:** групувати вихідні пакети в локальний буфер під локом, викликати хост після
  зняття; або формально заборонити реєнтрантність у Safety-контракті + debug-assert.
- **Acceptance:** реєнтрантний тест-хост не дедлочиться (або контракт-тест документує заборону).

### 3.9 RadAPI v1: перевірка vtable + Send/Sync контракт [Med, latent]
- **Де:** `RadAPI/src/v1/plugin.rs:10-32` — `unsafe impl Send/Sync`, методи дереференсять
  поля без перевірки `struct_size`/`api_version`; прод-завантажувача нативних плагінів
  через цей vtable немає (латентно). `read_radonfig(name)` — traversal на совісті хоста.
- **Фікс:** перевірка `struct_size >= size_of` + `api_version` у `from_raw`/`capabilities()`;
  задокументувати Send/Sync-контракт хоста або прибрати `Sync`; у майбутній хост-реалізації
  `read_radonfig` — allowlist імен.
- **Acceptance:** «старий» vtable у тесті відхиляється, не читається OOB.

### 3.10 FFI-дрібниці [Low]
- `read_utf8_slice` без cap довжини (`abi.rs:71-76`, `RadON/abi:40-46`, `logic_abi.rs:101-107`)
  — додати sanity-cap; сумарна квота blob-сховища (зараз per-value 256 MiB, сумарної немає).
- TOCTOU хеш→`dlopen` (`RadCore/version_package.rs:721-769` → `RadServer/main.rs:141-153`):
  верифікація + shadow-копія (патерн `logic_reload::prepare`) або fd-based load де доступно.
- `logic_reload` hot-swap без хеш-пину (`logic_reload.rs:263-333`, латентно — watcher
  `RadServer/logic_watch.rs:31-44` не підключений до сервера): пін SHA-256 кандидата в конфігу
  **до** підключення watcher'а.

---

## Фаза 4 — Цілісність оновлень і release/supply-chain

### 4.1 Підпис релізів Ed25519 [High, L] (model f)
- **Де:** підписів немає ніде (grep: лише HMAC forwarding і Velocity); sidecar-и
  генеруються в тому ж джобі, що аплоад (`release.yml:161-187`); клієнт перевіряє лише
  SHA-256 із того ж каналу (1.4 робить fail-closed, але автентичності це не дає).
- **Фікс:** приватний ключ — у CI-секреті (або офлайн HSM/ноутбук); публічний ключ зашитий
  в бінарник; CI підписує кожен ассет (minisign-сумісний формат), клієнт перевіряє
  підпис **обов'язково** (немає/валідність — hard fail), sidecar лишається integrity-шаром.
  Покрити підписом: launcher-бінарники, version DLL/so, RadAPI DLL, `.wasm`-радони (3.6).
- **Acceptance:** підміна ассета в каналі без ключа не застосовується (e2e з фейковим релізом);
  ротація ключа описана в `docs/OPERATIONS.md`.

### 4.2 RadAPI DLL: пін існуючого файлу [Med] (model f)
- **Де:** наявний `apis/v1/<lib>` завантажується за самозвітом `rad_api_abi_version()==1`
  (`RadProxy/radon/api_runtime.rs:65-113`, `RadServer/api_install.rs:96-113`), скачування
  тригериться наявністю радона в `radons/` (`RadCore/app/api_runtime.rs:48-62`) навіть без
  auto-update; у Proxy `Library` одразу відкидається (dllopen уже здійснив код конструкторів).
- **Фікс:** пін хешу RadAPI у хості або верифікація існуючого файлу тим же механізмом
  (1.3/4.1); не вантажити неверифіковану DLL повторно на кожному reload.
- **Acceptance:** підмінений локальний DLL не завантажується (тест).

### 4.3 Semver-гейти скрізь (anti-downgrade) [Med]
- **Де:** launcher захищений (`is_newer_version`, `auto_update.rs:72-77`), а version DLL
  і RadAPI тригеряться `current != latest` (`RadServer/auto_update.rs:104,137`,
  `RadProxy/auto_update.rs:117`) — видалення релізу котить назад.
- **Фікс:** той самий строгий semver `>` гейт на всіх компонентах.
- **Acceptance:** «старіший» тег ігнорується тестами.

### 4.4 Автооновлення радонів: allowlist + sanitize `id` [Med] (model e)
- **Де:** `scan_radon_github_targets`/`check_and_update_radons` (`auto_update.rs:1095-1166`):
  repo береться з `radons/*.toml`, `id` без санітизації у `format!("{}.wasm", id)` + `join`
  (`id="../../x"` виводить запис за межі `radons/`); дефолт `radons: true` (`:166`).
- **Фікс:** allowlist власників або дефолт off для third-party; sanitize
  `id` (`^[A-Za-z0-9_-]+$`) до побудови шляху; попередження про довіру репозиторію в доках.
- **Acceptance:** traversal-`id` відхиляється тестом; нема allowlist — нема автооновлення.

### 4.5 Pterodactyl-яйця: checksum + bind [Med]
- **Де:** `deploy/egg-*.json:25` — `curl -o rad-proxy && chmod +x` без звірки хешу;
  `server-ip=0.0.0.0` примусово (`:18,21`); образ без digest (`ghcr.io/pelican-dev/yolks:debian`);
  `RADBYTE_VERSION` без regex-валідації формату тегу (на відміну від `RadTools/release.rs:128-136`).
- **Фікс:** тягнути `.sha256` sidecar (а з 4.1 — підпис) і звіряти перед `chmod +x`;
  `server-ip` змінна панелі/loopback за дефолтом; пін образу за digest;
  regex-валідація тегу як у RadTools.
- **Acceptance:** підмінений ассет у яйці не виконується; дефолт — не `0.0.0.0` без попередження.

### 4.6 CI-харденінг [Med-High]
- **Де:** жоден action не запінений за SHA (усі `@v4/@v2/@stable`, `cargo-zigbuild` — гілка);
  `persist-credentials` ніде не вимкнено; `permissions: contents: write` на весь
  `release.yml` (`:9-10`) включно з білд-джобами; у `ci.yml`/`bench.yml` `permissions:` відсутній;
  Dependabot відсутній. Позитив (верифіковано): `pull_request_target` немає, ін'єкцій
  `github.event.*` у `run:` немає, draft→publish гейтинг працює, гонка ассетів із `22363ed` закрита.
- **Фікс:** SHA-пінінг усіх actions + Dependabot (`github-actions` і `cargo`);
  `permissions: contents: read` для ci/bench, `contents: write` лише publish-джобі;
  `persist-credentials: false` у білд-джобах; пін версії cargo-zigbuild;
  тулчейн у `bench.yml` запинити `1.100` (0.3).
- **Acceptance:** grep — усі `uses:` за SHA; same-repo білд не має write-токена в досяжності коду PR.

### 4.7 Залежності: прибрати антиквар [Med]
- **Де:** `parking_lot 0.5` (`Cargo.toml:49`) тягне `parking_lot_core 0.2.14` → `rand 0.4.6`
  (2017) + `smallvec 0.6.14` + `winapi`; дублі rand ×3 / rand_core ×4 / base64 ×2 /
  hashbrown ×2 / syn 2+3 / getrandom ×2 / windows-sys 0.52+0.61. Позитив: git-залежностей
  і `[patch]` немає, власних `build.rs` немає, скрізь `--locked`.
- **Фікс:** `parking_lot → 0.12` (API сумісний); оновити ланцюг reqwest; ціль — одна версія
  `rand` на воркспейс; результат закріпити в `deny.toml` (0.4). Винести літеральні версії
  (`parking_lot`, `rustc-hash`, `libc` у крейтах) у workspace.dependencies.
- **Acceptance:** `cargo tree -d` чистий або залишкові дублі обґрунтовано в deny.toml.

### 4.8 Release-конвеєр: прибрати host-збірку rad-tools [Med, перф] (детальніше 8.12)
- **Де:** `release.yml:149-160` — після `--target`-збірки `cargo run -p rad-tools --release
  stage-release` у кожній із 8 матричних джоб; `stage()` — просто `fs::copy` (`release.rs:70-110`).
- **Фікс:** shell `cp` або артефакт між джобами.

---

## Фаза 5 — Вміст як вхідні дані: парсинг файлів, світ, autosave

### 5.1 Density-граф: `Arc`-піддерева + бюджети [High] (model c)
- **Де:** `v26_3/world/vanilla/density_json.rs:63-86` — `resolve_named` клонує дерево
  на кожне посилання; `lerp` клонує child-и (`:230-242`), `interval_select` — input на поріг
  (`:191-228`). Ланцюж `f1=add(f0,f0)…` → 2ⁿ вузлів. Цикли ловить `resolving`, глибину/кількість — ні.
  Глибина самого JSON обмежена serde, розворот графа — ні. Плюс `octave_count` — 1.9.
- **Фікс:** спільне використання піддерев через `Arc`/індекси вузлів замість клонування;
  бюджети: кількість вузлів після розвороту, глибина рекурсії `compute`.
  **Перф-супутка:** той самий фікс прибирає клони в гарячій генерації (див. 8.6).
- **Acceptance:** експоненційний фікс-датапак → контрольована помилка; oracle-паритет
  на валідних датапаках (вихід генерації ідентичний до/після — обов'язково).

### 5.2 Капи на читання файлів із диска [Med] (model c)
- **Де:** playerdata/level.dat — повне читання до `take(4 MiB)` лише на розпакованому потоці
  (`net/mod.rs:1236-1241`, `world/mod.rs:155-164`); `legacy-json/stats read_to_string` без ліміту
  (`net/mod.rs:1253,1259`); `RadCore/profile_cache.rs:90` `fs::read` без ліміту;
  structure-NBT — під 1.9 (gzip без капу, `:213-216`).
- **Фікс:** `take(MAX+1)` + перевірка стиснутого розміру за metadata до `read_to_string`/`read`.
- **Acceptance:** гігантський `.dat`-фікс не кладе процес.

### 5.3 Anvil: атомарність запису регіону [Med, L] (data-loss)
- **Де:** чесно задокументовано в коді — `world/anvil/region.rs:420-439`:
  in-place перезапис секторів (`:515-516`), два `sync_all` (`:556,563`),
  dir-sync на Windows — no-op (`:411-415`); playerdata — немає sync каталогу після rename
  (`net/mod.rs:1326-1328`). Power-loss під час перезапису заголовка/даних лишає змішану версію.
- **Фікс:** нові сектори завжди append + COW-заголовок, або checksum/journal на чанк
  (терпимість до torn write). Порядок payload→sync→header для append уже коректний —
  поширити на rewrite.
- **Acceptance:** crash-injection тест (kill під час запису регіону) — світ відновлюваний.

### 5.4 Dirty-chunks кодинг у `spawn_blocking` і інкрементальний dirty-set [Med, перф+доступність]
- **Де:** `snapshot_dirty_chunks` кодує кожен dirty-чанк під `world.read()`
  (`world/mod.rs:858-875`, виклик `net/mod.rs:1440-1446`); `save_all` await-иться на тіку
  (`tick.rs:596-611`); eviction: O(N) `min_by_key` + sync encode/flush під write-lock
  (`world/mod.rs:1067-1125`), 2×`sync_all` на регіон (`region.rs:420-426`).
- **Фікс:** снапшоти `Arc`/ревізії під локом → кодування в `spawn_blocking`
  (revision-guard `mark_chunks_saved` уже є); інкрементальний dirty-set замість скану;
  O(1) LRU-черга замість `min_by_key`; eviction-флаш через чергу запису (див. 9.6 —
  наявна `AsyncSaveQueue` нарешті підключити або видалити).
- **Acceptance:** autosave великого світу не дає спайку тіка (бенч 0.1/логи тіка).

### 5.5 Панік-стійкість: супервізор тіка і `lock_or_recover` [Med]
- **Де:** tick-таск без супервізора (`lib.rs:234`, лише `let _ = tick_handle.await`) —
  паніка в sim/entity = «зомбі-сервер» (accept живе, тік мертвий);
  `encode().unwrap()` у тіці (`tick.rs:386,446,518,536,547,557`, нині недосяжні —
  пакети числові, але це регресійний ризик); ~16× `inventory.lock().unwrap()`
  (`net/play/mod.rs:245-1883` та ін.) і ~35× `expect("poisoned")` на shared-станах
  проксі (`RadProxy/src/proxy/mod.rs:289-1094`) — отруєння каскадить.
  Позитивний патерн уже є: `play_helpers.rs:531-535` (`PoisonError::into_inner`).
- **Фікс:** єдиний helper `lock_or_recover()` на shared-локи замість unwrap/expect;
  `if let Ok` + логування на encode у тіці; моніторинг/алерт на смерть tick-таску
  (JoinHandle-спостереження) або супервізор із рестартом.
- **Acceptance:** отруєний інвентар не кладе сесію/процес; смерть тіка видима в логах/метриках.

---

## Фаза 6 — Ігрова логіка: експлойти автентифікованого гравця (model b)

### 6.1 Movement: накопичувальний budget і гравітація [High]
- **Де:** `RadVersions/common/src/physics.rs:172-187` — max step `12..120 × elapsed.clamp(0.05,0.5)`;
  валідатор (`physics.rs:156-305`) — лише швидкість + AABB-sweep, без вертикальної швидкості/гравітації.
  Підсилення: пакети кожні ~10 мс → slack 0.05 на пакет → **~110 бл/с легально**; survival-політ угору.
- **Фікс:** token-bucket за стінним часом без per-packet slack; вертикальна модель
  (гравітація/макс. вертик. швидкість) хоча б для survival; rate-limit рухових пакетів.
- **Acceptance:** speed/fly-фікс-клієнт відхиляється або клампиться; легальний рух (біг/стрибки/транспорт) не страждає (тести руху).

### 6.2 Reach і LOS [Med]
- **Де:** усі перевірки — евклідова відстань ≤6 блоків до центру, без raycast і без «погляду»:
  `play/use_item_on.rs:30-36,56-61`, майнінг `play/mod.rs:1261-1267`, атака `:932-939,1033-1038`,
  годування `:875-882`, контейнери `play/containers.rs:32-37` (ваніль: 3 survival / 5 creative).
  Невалідний `face` тихо повертає позицію (`net/mod.rs:1852-1862`).
- **Фікс:** raycast від очей за look-вектором; ванільні reach; `face ∈ 0..=5` із відхиленням невалідного.
- **Acceptance:** взаємодія крізь стіну/за спиною відхиляється тестами.

### 6.3 Outbound-бюджет: справедливість і droppable-трафік [Med]
- **Де:** `net/outbound.rs:21-26,31,42,398-413` — 4 slow-клієнти (4×64 MiB) забивають
  глобальний 256 MiB; далі `try_send` **відключає чесного** гравця при broadcast.
  Проблема визнана в коментарі коду.
- **Фікс:** справедлива частка глобального бюджету на гравця; чанки (droppable) і важливі
  пакети — окремі класи черги: переповнення droppable → дроп, не дисконект.
- **Acceptance:** тест: 4+ slow-клієнти не впливають на доставку честним.

### 6.4 Rate-limit у play-циклі сервера [Med] (разом із 2.4)
- **Де:** чат/команди/suggestions без кулдаунів (`play/mod.rs:1989-2062`,
  suggestions синхронно сканує всі предмети — `commands/mod.rs:614-646`);
  interact-циклу немає.
- **Фікс:** per-player buckets за типом пакета; чат ≤256 символів; троттлінг suggestions.
- **Acceptance:** chat-flood не ампліфікується в outbound; suggestions під флудом деградують контрольовано.

### 6.5 `/dimension` без порталу для будь-якого гравця [Med]
- **Де:** `commands/mod.rs:51-55` (`min_level: 0`), гілка `:2033-2055` без перевірки прав/порталу.
- **Фікс:** прибрати з публічних команд або вимагати портал/рівень; кулдаун переходу.
- **Acceptance:** гравець рівня 0 не потрапляє в Nether/End командою.

### 6.6 Дії мертвого/спектатора [Low]
- **Де:** атака без `dead`-перевірки (`play/mod.rs:911-948,1025-1047`), дроп/offhand
  (`:1202-1251`), контейнери (`play/containers.rs:7-19`), годування (`:851-909`).
  Майнінг перевіряє (`:1255-1267`) — неконсистентно.
- **Фікс:** early-return `dead || mode==3` на початку цих хендлерів.
- **Acceptance:** тести на кожен шлях.

### 6.7 Капи спавну сутностей [Low-Med]
- **Де:** `/summon` босів/транспорту оминає `max_mobs` (`commands/mod.rs:1119-1162`, безпечні моби — `:1086`);
  creative-дроп спавнить ентіті на пакет без споживання/капу (`play/mod.rs:1177-1189`),
  тік мерджу — O(N²) по всіх предметах (`gameplay/entity.rs:2126-2153`, див. 8.7).
- **Фікс:** єдиний кап на всі ентіті (моби+боси+транспорт+дропи) per-player/чанку;
  просторовий індекс для мерджу (8.7).
- **Acceptance:** флуд сутностями впирається в кап; тік не деградує квадратично.

### 6.8 Username-валідація: єдина сувора скрізь [Low-Med] (model a, прямий доступ)
- **Де:** проксі — ASCII alnum/`_` ≤16 (`proxy/login.rs:32-38`); бекенд —
  лише ∉ control і ≤16 UTF-16 (`v26_3/net/login.rs:223-228`): пробіли/`§`/юнікод-конфузабельні
  (візуальна імперсонація; пробільні імена неможливо кікнути — парсинг першого токена,
  `commands/mod.rs:1438-1465`). Username→path traversal не знайдено (файли — лише UUID, `net/mod.rs:1207-1215`).
- **Фікс:** однакова валідація ASCII alnum/`_` на всіх компонентах;
  попередження при Legacy-forwarding без секрету (довіра UUID із handshake —
  `net/login.rs:170-176` + op за довіреним UUID `access.rs:345-349`; стандартна межа
  довіри Bungee — лише явне попередження/allowlist bind, 1.5).
- **Acceptance:** пробільне/юнікодне ім'я на бекенді відхиляється тестом.

### 6.9 ChunkBatchReceived flow-control [Low] (разом із перф 9.5)
- **Де:** єдиний TODO репо: хендлер лише логує (`play/mod.rs:1144`, `net/mod.rs:224-232`);
  кредит без нижнього clamp (`i32::MIN` → self-DoS сесії); production-стрімер кредит ігнорує.
- **Фікс:** clamp `0..=128` + валідація; реалізувати динамічний flow-control або
  видалити мертвий шлях чесно (і TODO, і кредитне поле, якщо не використовується стрімером).

### 6.10 Позитив (не ламати при рефакторингу)
- Команди бекенда перевіряють рівень у кожній гілці; проксі-команди — із live-конфігу;
  повторна перевірка ban/whitelist після Mojang-auth (`proxy/login.rs:201-229`);
  case-bypass адмінів не знайдено (ASCII-only + `to_ascii_lowercase` консистентні);
  дубль-логіни відсікаються атомарно (`try_register_player`, `play/mod.rs:435-449`).

---

## Фаза 7 — Обмеження ресурсів і availability (довгий аптайм)

- [ ] **7.1 Insert-only множини: pruning** [Low-Med]
  `loaded_extra_chunks` (`net/mod.rs:419,895-901`) і `session_chunks` (`entity.rs:729-731,802,1067,1837,2112`)
  ростуть без чищення. *Acceptance:* після сейву/вивантаження множини зведені до актуально
  завантажених; soak-тест на ріст RAM.
- [ ] **7.2 Profile-cache: LRU-кап** [Low]
  `RadCore/profile_cache.rs:40,90,134-143` — мапа без eviction + повний перезапис JSON на кожен логін
  (offline-ім'я = новий запис). *Acceptance:* кап за кількістю/розміром, інкрементальний запис або батч.
- [ ] **7.3 Кеш чанків при disk-full** [Med]
  Невдалі флеші лишають чанк у кеші (`world/mod.rs:1071,1105`), цикл eviction завершується
  «усі невдалі» (`:1079-1081`) — кеш перевищує ліміт необмежено + insert продовжує йти
  (`:987-989,1067-1124`). *Acceptance:* при перманентному IO-fail — деградація з логуванням/алертом,
  а не тихе розбухання; чанк не витісняється з не-зафлещеним dirty-станом.
- [ ] **7.4 Глобальний бюджет density-кешів** [Med]
  65536 записів **на вузол** (`density.rs:11-16,374-376`) × N вузлів datapack-дерева,
  живуть увесь час світу (`world/mod.rs:1186-1226`); wholesale `clear()` змінює значення
  посеред генерації (детермінізм!). *Acceptance:* спільний ліміт на генератор +
  префіксна евкція за чанком замість clear-all; oracle-паритет.
- [ ] **7.5 Обмежені канали замість unbounded (8 сайтів)** [Med]
  `PlayerControl` (`proxy/mod.rs:151`, `login.rs:251,1336`), `chest_sync`
  (`v26_3/play/mod.rs:366`), console-команди у 3 бінарниках. Застряглий споживач накопичує
  необмежено (компрометований бекенд флудить `Message ALL` — 2.2/B4).
  *Acceptance:* `mpsc::channel(64)` / coalescing для chat і chest_sync (watch/Notify,
  семантика «остання позиція»); метрика дропів. Плюс перф: `Arc<str>` у `PlayerControl`
  замість клонів String на отримувача (`proxy/mod.rs:508-523,757-800`).
- [ ] **7.6 Snapshot dirty-chunks у пам'яті** [Low]
  Усі енкоджені dirty-чанки одночасно (`world/mod.rs:858-875`); стрімер тримає другі копії
  колонок (8.5). *Acceptance:* стрімінг запису в `spawn_blocking`-контекст із 5.4, пікова RAM на autosave обмежена.
- [ ] **7.7 Status-passthrough: кеш per-protocol + single-flight** [Low] (model a)
  Один слот кешу (`proxy/mod.rs:1043-1100`) — чергування протоколів трешить; конкурентні піни
  дублюють fetch. *Acceptance:* `FxHashMap<protocol,_>` + coalescing як `BackendProbes`;
  `favicon: Arc<str>` (8.11). Пом'якшено per-IP лімітом 25/с — не критично, але дешево.
- [ ] **7.8 LoginLimiter перміт на всю сесію** [Low]
  У v26_3 перміт тримається всю сесію (`lib.rs:45-83,318-334`) — 64 порожні логіни блокують легітимних.
  *Acceptance:* перміт лише на фазу логіну або більший капі/окремий ліміт на «повнокровні» сесії.

---

## Фаза 8 — Продуктивність: швидкі перемоги (S) і RustProxy/Versions M-пункти

> Порядок S-пунктів — за ефектом. Бенч (0.1/0.2) — перед кожним M-пунктом.

### Швидкі (S)

- [ ] **8.1 FNV-1a по байту → FxHasher** [High impact]
  `RadProxy/src/net/stream.rs:29-40,177-198,242-268` — серійний multiply на кожен запис
  клієнту (кадр 1 MiB ≈ 1 мс до AES; retry рахує хеш двічі).
  `rustc-hash` уже в deps. *Acceptance:* бенч stream-write; retry-matching тести зелені.
- [ ] **8.2 Синхронне IO конфігу → `spawn_blocking`** [High]
  `proxy/play.rs:767-974` (`set_*` під std-локом + `sync_all`, `config/mod.rs:1442-1485`)
  і console-reload у async control loop (`proxy/main.rs:901,981+` — 3.1-суміжно, тут перф:
  thread-per-core воркер не замерзає на reload). *Acceptance:* reload під навантаженням не фризить.
- [ ] **8.3 LRU-insert лише на вставку чанка** [High]
  `v26_3/world/mod.rs:1051` — insert на кожен block access (3 хеш-лукапи/блок у sim/physics).
  Читання через наявний `cached_block_in`; LRU-only-on-load або квантоване оновлення.
  *Acceptance:* бенч sim/physics; точність eviction прийнятна (грубіша — ок).
- [ ] **8.4 Movement: один `world.write()` + `AtomicU64` activity** [High]
  Два write на пакет (`play_helpers.rs:77,125` — валідація + fall-блоки) +
  `players.write()` лише заради `last_activity` (`play/mod.rs:669-675`).
  *Acceptance:* бенч; тік-луп менше чекає write-локів тіка.
- [ ] **8.5 `Arc<ChunkColumn>` + `make_mut`** [High, M за обсягом]
  Глибокий клон на insert (`world/mod.rs:995-1002`, до 192 KiB/колонку) + друга копія у стрімера
  (`play_helpers.rs:387-388`). CoW при першій мутації зберігає snapshot-ізоляцію стрімера
  (коментарі `play_helpers.rs:330-344`). *Acceptance:* −1 глибокий клон/чанок на хвилю; тести стрімера.
- [ ] **8.6 Менші стартові буфери сесій (Proxy) + fast-path lowercase** [Low-Med]
  256 KiB retained capacity з народження (`play.rs:33-36`; ×8192 ≈ 2 GiB) → старт 8–16 KiB.
  `to_ascii_lowercase` (~30 сайтів) → fast-path `is_ascii_lowercase` без алокації.
  `can_access_server`/`routing.rs:61-70` — прокинути готовий lowercase username з логіну.
- [ ] **8.7 `block_by_state` без String-клона** [Med]
  `registries.rs:449-474` + `RadCore/registry_provider.rs:204-219` — хіт кешу клонує entry
  з String; memoized-обгортка в `ArcPackageRegistryProvider` (`registries.rs:16-87`),
  кеш `state→shape` у common. *Acceptance:* профілювання колізій/shape-лукапів.
- [ ] **8.8 Scratch-буфери тіка** [Med]
  `simulation_area` Vec щотіку (`tick.rs:709-713`), `player_targets` + lock інвентарю
  на гравця (`:728-757`), `previous_y` collect навіть без falling blocks (`:465-499`),
  портали: `block_by_name×2` клони + O(P²) retain (`:1534-1575`),
  pickup: `saved_inv` components.clone ×3 (`:1257-1313`, `inventory/mod.rs:292,302`).
  Перевикористовувані scratch у локальних змінних тіку (таск один, живе весь процес);
  портал-ентрі мемоїзувати. *Acceptance:* алокації/тік (бенч тіка 0.1).

### M-пункти (середні)

- [ ] **8.9 Увімкнути стиснення Play у v26_3** [High]
  Сервер не шле `SetCompression` взагалі (`net/mod.rs:1875-1878`, декодер `decode_frame(None)` `:1895`);
  кодек RadCore підтримує повністю (`codec.rs:378` `Compression::fast`). `SetCompression(256)`
  у Login + `encode_packet_with_compression_level(...,256, level 1)` на chunk-шляху мінімум.
  **Залежність безпеки:** межі декомпресії вже є (`take(expected+1)`, `codec.rs:267-305`) —
  увімкнення безпечне за умови тесту на zip-бомбу. *Acceptance:* −трафік на стримингу 2–5×
  (замір), CPU-вартість виміряна бенчем 0.1.
- [ ] **8.10 Кеш світла/пакетів чанків** [High — найбільший одиничний CPU-виграш сервера]
  Світло перераховується на КОЖНУ відправку кожному гравцю (`anvil/mod.rs:563-1010`):
  свіжі чанки завжди `dirty + vanilla_light=None` (`flat()/from_sections()` `:382,397`, редагування `:434`).
  ~106 KB занулених буферів + skylight по 98k блоків + BFS на пакет. Fast-path працює лише для
  імпортованих із `.mca`. *Фікс:* рахувати світло один раз при генерації/імпорті й зберігати
  в колонці (dirty лише при зміні блоків); або кеш `Arc<Bytes>` по
  `(dim,cx,cz,revision,+neighbor revisions)`; heightmap у тому самому проході
  (зараз окремий скан до 384×256, `:1019-1032`). *Оцінка:* −30…70% CPU стрімера.
  *Acceptance:* бенч `to_packet` (0.1) чистих/dirty; візуальна/байтова ідентичність пакетів.
- [ ] **8.11 Proxy: один peek, прямі записи, менше копій** [High]
  Подвійний inflate + `Vec`-алокація на пакет (`play.rs:380-437,1095-1141`);
  staging-копія кадра (`:406,450,555,1101,1160`) при тому, що legacy пише напряму з read-буфера (`:349,1068`);
  `decode_raw_frame_slice` → `Bytes::copy_from_slice` (`codec.rs:160`).
  *Фікс:* один peek достатнього префіксу + scratch-буфер у сесії; безперервні raw-ділянки —
  слайсом `client_buf` напряму (dirty-flag, коли нічого не вирізано/не перекодовано).
  *Acceptance:* бенч 0.2 (compression on/off) — −1 inflate, −1 memcpy/пакет.
- [ ] **8.12 Codec: прибрати потрійне копіювання** [Med]
  `RadCore/codec.rs:379,405,425-433` — тіло → проміжний `BytesMut` → `Vec` під zlib → копія в dst;
  `encode_to_bytes` без резерву (`v26_3/net/mod.rs:1875`).
  *Фікс:* енкодити тіло напряму у `ZlibEncoder`-write-обгортку; small-buffer/thread-local
  переиспользуемый буфер для тіка; `reserve` від відомого розміру чанка.
  *Acceptance:* бенч protocol (існуючий `protocol_bench`) + 0.1.
- [ ] **8.13 Density compute поза write lock** [High, **лише після 5.1-передумови**]
  Miss рахується під `cache.write()` (`density.rs:369-378,391-400,414-422`) — rayon-воркери
  (хвиля 32) серіалізуються. **Передумова-ризик C1:** FlatCache рахує значення в координатах
  першого викликача, а не вузла сітки (`density.rs:355-373`, ключ cell, `compute(x,y,z)` фактичних) —
  поки координати не снапнуто до `(cell_x*4, cell_y*8, cell_z*4)`, compute-off-lock змінить результат
  від гонки воркерів. Порядок: (а) снап координат + FlatCache-детермінізм; (б) oracle A/B
  (ідентичний вихід); (в) compute поза локом, `entry().or_insert()`.
  *Acceptance:* oracle wall-time + ідентичність; паралелізм на cold generation.
- [ ] **8.14 Spatial index для сутностей** [High]
  `chunk_buckets` існують (`entity.rs:722-732`), але `mobs_in_chunk` — лише тести;
  тік ітерує всіх мобів (`:1277-1280`), `mob_paths.retain` по всіх (`:1273`),
  снаряди сканують усіх (`:1888-1901`), dropped items — `keys().collect()` + O(N²) мердж (`:1985,2138-2153`).
  `points.remove(0)` — O(n) зсув на waypoint (`:1585`) → `VecDeque`/індекс.
  *Фікс:* ітерувати бакети sim-area (патерн уже є для chunk_moves `:1833-1846`);
  бакети для dropped/projectiles; мердж — лише сусідні чанки keeper'а (і 6.7).
  *Acceptance:* бенч тіка 256 мобів; масштаб — від кількості в area, не у світі.
- [ ] **8.15 `.mca` читання і rayon — `spawn_blocking`** [High]
  Інвертований spawn_blocking: sync `File::open` + 8 KiB header + zlib на кожен чанк
  (`region.rs:266-320`) в async-стрімере (`play_helpers.rs:713-714`) і `into_par_iter().collect()`
  просто з async-таски (`async_chunks.rs:162-168` ← `play_helpers.rs:378-379,732`).
  Плюс extras перечитують payload (до 3 open/decompress/чанок).
  *Фікс:* один `spawn_blocking` на батч координат (агреговані BE/ticks/entities);
  кеш хедера регіону з інвалідацією у врайтері або групувати батч за регіоном;
  extras злити в один прохід. *Acceptance:* join-латентність під масовим входом не деградує.
- [ ] **8.16 Join-шлях сервера: снапшоти замість clone/encode під локами** [Med]
  Під `players.write()` клонуються username/properties усіх гравців + кодується `SpawnEntity`
  (`play/mod.rs:442-527`); `recipes.read().clone()` — весь `Vec<DataPackRecipe>` на join (`:214`);
  broadcast-сканування всіх гравців на кожну mob-подію (`net/mod.rs:846-858`, `tick.rs:837-869`);
  рух гравця — без view-distance фільтра (`play_helpers.rs:212-260`, на відміну від мобів).
  *Фікс:* снапшот мінімумів → drop локa → encode; `recipes: Arc<Vec<_>>`;
  view-distance для player-move; батчити Move+RotateHead в один буфер.
- [ ] **8.17 Hold/auto_return: probe-гейти замість штормів** [Med]
  Join-hold до 600 конектів/хв/гравця (`login.rs:959-1016`, `poll<200` → безумовний конект);
  restart-hold конект per-player на poll (`:1151-1185`); `auto_return` блокує `select!`
  до 500 мс кожні 5 с (`play.rs:166-186`). *Фікс:* скрізь coalesced `probe_ready` +
  конект за переходом стану/backoff. *Acceptance:* при мертвому бекенді — конекти лише за сигналом готовності.
- [ ] **8.18 WASM: linker-once у v26_3 + пул інстансів** [Med] (разом із 3.2, 9.4)
  Сервер перебудовує `Linker::new` + усі `func_wrap` на кожен виклик
  (`v26_3/radon/mod.rs:88-119`), proxy кешує. Плюс proxy instantiate+клони рядків на хук
  (`RadProxy/radon/mod.rs:179-210,258-300`: `config.clone()`, `ip.to_string()`;
  host-func'и клонують рядки state `:137-164`; `config: Arc<str>`).
- [ ] **8.19 Generate chunk: scratch і cell-роздільність** [Med-High]
  `vec![0.0; 256*384]` ≈768 KiB/чанок (`vanilla/mod.rs:781`); `NoiseChunk` 1225 compute (`density.rs:501-511`);
  `refined_density` добиває прямим compute (`mod.rs:749-750`); не-datapack — 3D-offset
  на кожен із 98k блоків (`:655-679,806`); клімат на колонку/4-блочну смугу (`:827,980,1020-1033`);
  `surface_height_at` лінійний скан 384 compute (`:683-696`, гейтиться кандидатами структур).
  *Фікс:* reusable scratch на rayon-воркер (thread_local); клімат/offset на cell-роздільності;
  band_cache також для biome-клітинок. *Acceptance:* oracle-паритет + throughput бенч 0.1.
- [ ] **8.20 Status-шлях proxy: Arc favicon і кеш per-protocol** (разом із 7.7) [Med]
  `favicon.clone()` десятки КБ на пінг (`mod.rs:985`); дві майже дубльовані реалізації
  `handle_status`/`handle_status_stack` (`:1362-1538`) — звести до однієї після оптимізацій.
- [ ] **8.21 `stronghold_chunks()` кеш** [Low] — клон Vec(128 пар) на генерацію чанка
  (`structures.rs:446-460`) → `Arc<[...]>`. Free win, робити попутно.
- [ ] **8.22 RSA keypair як `Arc`** [Low] — `login.rs:1805-1814` клон ключа+DER на логін заради spawn_blocking.

---

## Фаза 9 — Стратегічні (L): архітектура і єдина інфраструктура

- [ ] **9.1 God-lock `ServerState`: снапшоти → шардинг** [High ефект / High ризик]
  22 parking_lot RwLock в одному стейті (`v26_3/net/mod.rs:415-462`), 128 read / 183 write
  по воркспейсу. Етап 1 (дешево): мінімум полів під коротким локом, encode поза локами,
  усунення вкладених тримань (`tick.rs:729-736` players+inventories+inv;
  `play/mod.rs:652-656` containers→inventory). Етап 2: per-player `Arc<Mutex<PlayerSession>>`/шардинг.
  *Acceptance:* кожен етап — під навантажувальним тестом (0.1 + багатогравцевий soak).
- [ ] **9.2 Legacy tick-шлях чанків** [High, латентно]
  Під `players.write()+world.write()` encode із потенційною генерацією (`tick.rs:338,359-369`);
  за коментарем черга зазвичай порожня (стрімер володіє доставкою). Видалити або енкодити
  без локів як стрімер. *Acceptance:* шлях або мертвий, або без локів; тест на непорожню чергу.
- [ ] **9.3 ProxyState: DashMap/шардинг + лічильники** [Med]
  Один std `Mutex<HashMap>` на все (`proxy/mod.rs:176-182`, 40 `.lock()` у файлі);
  `server_player_counts()` клонує всю мапу на кожен LeastPlayers-роутінг (`:303-308,450`).
  *Фікс:* шардинг за останньою літерою імені або DashMap; counts — агрегати лічильниками.
  Не ламати атомарність `try_register_player` (`:344-382`). Статус-кеш уже є (`:952-1031`) — позитив.
- [ ] **9.4 Спільний wasmi-хост у RadCore/RadON** [Med]
  Дублі: proxy 773 рядки і v26_3 858 рядків з ідентичними лімітами/реєстрацією.
  Один білдер: `WasmLimits`, `build_store_and_instance`, host-функції параметризовано
  (proxy-hook-логика ≠ server-actions). Закриває 3.4/8.18 одним шляхом.
- [ ] **9.5 Генерація: внутрішньочанкова паралельність** [Low-Med]
  `generate_chunk` серійна, паралелізм лише між чанками; перша хвиля логіну (9 чанків) —
  повна latency одного чанка. Опційно: паралель по смугах секцій для великих чанків.
- [ ] **9.6 Мертва інфраструктура: підключити або видалити** [Med]
  `AsyncChunkPipeline` (`async_chunks.rs:55-149`, необмежений `results: Vec`),
  `AsyncSaveQueue` (`:261-334`, std mpsc без ліміту), `TickProfiler` (`:338-397`),
  `tick_regions_parallel` (`parallel_tick.rs:24-40`, без `&mut WorldState` — непридатний) —
  у проді не викликається, лише тести/e2e. `AsyncSaveQueue` підключити до 5.4 — інакше видалити все.
  RadLimbo: мертві `PrebakedChunkCache`/`LimboRadonGate` (`net/mod.rs:754-802`) і 5 unused полів конфігу.
- [ ] **9.7 `auto_update` — один `LauncherSpec` у RadCore** [Med]
  4 паралельні реалізації (RadCore 1951 рядок + RadServer 544 + RadProxy 180 + RadLimbo 134),
  три reqwest-клієнти/URL-шаблони/послідовності stage→verify→restart — дрейф гарантований
  (1.3/1.4/2.5/4.3 робити вже на спільному шаблоні, щоб не правити 3 рази).
- [ ] **9.8 Mimalloc у серверній DLL** [Med, обережно]
  Хост RadServer ставить `MiMalloc` (`main.rs:24-25`), у cdylib v26_3 глобального алокатора немає —
  алокації DLL ідуть системним. Увімкнення потребує перевірки, що жоден об'єкт не перетинає
  FFI-кордон із різними алокаторами. Тестувати, не всліпу. (Перф 8.10/8.11 залежать.)
- [ ] **9.9 Release-профіль: експеримент `lto="fat"`** [Low]
  На бенчі protocol + oracle worldgen; ціна — час збірки. `panic=unwind` не чіпати (див. правила).
  `.cargo/config.toml` лишати portable (target-cpu=native — лише для self-hosted у доках).

---

## Фаза 10 — Здоров'я коду і документація

- [ ] **10.1 Мертві фічі RadProxy: реалізувати або видалити** [Med]
  Restart-MOTD: `set_backend_restarting` без прод-викликів (`mod.rs:919-935` — лише тест);
  limbo-ескалація `should_escalate_to_limbo` лише тест (`mod.rs:1570-1576`), конфіг
  `limbo_server/limbo_after_secs` мовчки ігнорується;
  налаштування-noop: `ProxyConfig.ping` (`config/mod.rs:727`), `hold.keepalive_interval_seconds`
  (`:66`; петлі хардкодять 5с/2с — `login.rs:975,1120`), `discord_webhook_url` + `notify_*` (`:636-645`).
  *Acceptance:* кожна фіча або працює з тестом, або видалена з конфігу/шаблонів/документів.
  До рішення — попередження в логах «налаштування ігнорується» краще, ніж тиша.
- [ ] **10.2 Join-hold без keepalive у стані Login** [Low-Med]
  Довгий hold може вбити клієнта за login-таймаутом (`login.rs:1018-1034` — keepalive лише Configuration);
  control-повідомлення крім `Kick` у hold ковтаються (`:984-988,1142-1146`).
  *Acceptance:* keepalive надіслано/таймаут не спрацьовує під час hold; рішення щодо `SystemChat` у чергу — задокументовано.
- [ ] **10.3 Probe fail-open** [Low-Med]
  `BackendProbes::check_with` при падінні таски дає всім `true`; `pending.remove` перед `send`
  (`login.rs:858-887`) відкриває вікно дубль-проб; один `bool` на два протилежних питання.
  *Acceptance:* fail-closed семантика розділена (ready vs unknown), тести на падіння таски.
- [ ] **10.4 Дубльований код proxy** [Low, підтримка]
  Hot-upgrade експорт ×2 (`login.rs:608-692` і `:1642-1724`); inline-login у
  `resume_adopted_session` паралельно `complete_backend_login_for_switch`
  (`:1511-1634`); reload неатомарний для пари config+radons (`mod.rs:860-865` — вікно мішаного снапшоту;
  повна уніфікація свідомо відкладена у `f7dbce2` — робити разом із 1.2, дешевий refresh за epoch).
- [ ] **10.5 `SEA_LEVEL` 64 vs 63** [Low, factual]
  `RADBYTE_CODE_ANALYSIS.md` (не трекається git, у `.gitignore`, видалений у `22f409b`)
  каже 64; код — **63** (`v26_3/world/vanilla/mod.rs:29`, `worldgen.rs:1034`).
  З'ясувати правильне значення для 26.3 (oracle/ванільні дані), виправити код або документ;
  сам файл-документ видалити з робочої копії або повернути в git актуальним.
- [ ] **10.6 Порожні `scripts/` і `tools/`** [Info]
  У git порожні (локально лише `scripts/legal/`). Прибрати або задокументувати призначення.
  Дубль генераторів випадковостей конфіга: `check_output.txt`/`test_output.txt` видалені з git у `22f409b` — лишаються ігноровані залишки; почистити робочу копію.
- [ ] **10.7 Limbo status JSON на кожен пінг** [Low, перф]
  `serde_json::Value` + `to_string()` на запит (`RadLimbo/net/mod.rs:163-171`) —
  кеш закодованого кадру по `(online, epoch)` як у proxy.
- [ ] **10.8 Явні обмеження задокументувати в `docs/OPERATING_LIMITS.md`**
  Після Фаз 1–7: усі нові капи/ліміти (пакети, канали, бюджети, семафори) — одним розділом,
  щоб оператори не дізнавалися про них із падінь.

---

## Фаза 11 — Верифікація: fuzz, security-тести, loading

### 11.1 Fuzz-інфраструктура [M]
- **Зараз:** жодного таргету; `cargo-fuzz`/`proptest`/`arbitrary` не підключені.
  Є точкові malformed-тести (codec zlib/framing, глибокий NBT, битий заголовок регіону, HAProxy, імена).
- **Топ-цілі (за ризиком):** (1) serverbound play-декодери `handle_player_move`/`ContainerClick`/
  `UseItemOn`/`SetCreativeModeSlot`; (2) `decode_network_nbt` roundtrip;
  (3) `AnvilRegion::read_chunk_payload_checked` + `decode_storage_bytes_checked_with`;
  (4) `DensityResolver::resolve` на Value; (5) `parse_bungee_request`/`peek_frame_status` proxy;
  (6) `TargetSelector::parse` і парсер команд.
- *Acceptance:* `fuzz/` таргетів ≥ перших трьох; нічний прогін у CI (не в PR-гейті).

### 11.2 Регресійні security-тести (зводити разом із фіксами)
- Proxy: oversize/zip-bomb фрейми (зараз покриття лише codec-юнітів — `codec.rs:558-636`);
  mid-session revocation privileged (1.2); Bungee-гейти (2.2); verified identity (2.3);
  HAProxy spoof (2.6); offline-admin fail-closed (1.1).
- Server: dead/spectator дії (6.6); reach/LOS (6.2); movement-бюджет (6.1);
  dup-інвентар (1.8); sound `save_all` deadlock-стрес (1.7).
- WASM/FFI: host-дії ліміт (1.10); trap fail-closed (3.1); паніка FFI (3.7); vtable (3.9);
  datapack-бомби (1.9/5.1); update fail-closed і підміна ассета (1.3/1.4/4.1).

### 11.3 Навантажувальні тести
- Масовий join (50+ одночасно) — перевірка 8.15/A3-семaфорів і 8.16;
- Slow-client когорти (6.3) і status-flood із ротацією протоколів (7.7);
- Backend-restart шторм (8.17) — ліміт конектів на одиницю часу;
- Multi-hour soak на idle CPU (відома проблема панелі — `docs/IDLE_CPU_INVESTIGATION.md`):
  polling у wakeup-циклі v26_3 (`lib.rs:270-300` — `exists()`/`has_staged_binary_update()` щосекунди),
  RadLimbo 2-секундний полінг конфігу (`main.rs:194-203`) — замінити на notify, де можливо.

### 11.4 Release-гейти (визначення done для релізу)
- [ ] `cargo audit` чистий (або SUSPICIOUS-рядки 8.22/4.7 закриті апгрейдами);
- [ ] Бенчі 0.1/0.2 без регресій >5% до baseline;
- [ ] Fuzz smoke (короткий прогін) зелений;
- [ ] Підписи релізів на місці (4.1) або реліз свідомо позначено непідписаним у нотатках;
- [ ] Шаблони = кодові дефолти (1.5), `docs/OPERATING_LIMITS.md` оновлено (10.8).

---

## Додаток A — Вже зроблено добре (не ламати)

- Межі кадрів/декомпресії/NBT всюди витримані: `frame_len` кап до читання тіла,
  `take(expected+1)` + звірка довжини, ітеративний NBT глибина ≤512, `read_string`
  перевіряє `remaining` до алокації; allocation bombs через довжини полів не знайдено.
- Mojang online-mode, trust-ланцюг, HMAC-Velocity (`verify_slice`), атомарні claim-и,
  outbound-бюджети з RAII-permit (обмеження справедливості — 6.3, сам механізм коректний).
- Sandbox радонів без ФС/мережі/env (5–6 host-функцій із перевірками меж); `.radon` ніде не виконується.
- TLS скрізь rustls із верифікацією; `danger_accept_invalid_*` відсутній; repo/tag — compile-time.
- Version-package завантажувач: anti-traversal/symlink/size/SHA-256 до `Library::new`.
- Draft→publish гейтинг релізу; `pull_request_target` відсутній; секретів у репо/історії не знайдено.
- Останні perf-коміти (`22f409b`, `4e561fd`, `f7dbce2`) — справжні покращення
  (hedging, coalesced probes, per-batch metrics, RTT KeepAlive, reload offload, deadlines);
  залишкові прогалини закриваються цим планом по одному.

## Додаток B — Пріоритетна послідовність (якщо робити мінімум)

1. **Фаза 1 цілком** (1.1–1.10) — закриває Critical/High security і два High availability.
2. **1.10 + 2.1 + 2.2** і **5.1-капи** (якщо 5.1 повністю пізніше).
3. **Фаза 0** (бенчі) → **8.1, 8.3, 8.4, 8.2** (швидкі perf) → **8.9, 8.10** (великі серверні).
4. **4.1** (підпис релізів, L) — паралельно з усім, бо блокує довіру до авто-апдейту;
   до нього діє проміжний fail-closed (1.4).
5. Решта — за фазами; Фаза 9 — лише під навантажувальними тестами.

## Додаток C — Карта відповідності джерел

| Джерело аудиту | Пункти плану |
|---|---|
| Perf: RadProxy deep | 8.1, 8.2, 8.11, 8.17, 8.20, 8.22, 10.1–10.4, 2.2/2.6/2.7 (спільно) |
| Perf: RadCore/RadServer | 8.3–8.13, 8.18, 9.7, 9.9 |
| Perf: RadVersions/v26_3 | 8.3–8.8, 8.10, 8.13–8.16, 8.19, 9.1, 9.2, 9.5, 9.6 |
| Perf: concurrency/allocations | 2.4, 5.4, 7.5, 8.12, 9.1, 9.3, 11.3 |
| Perf: коміти/білд/CI | 0.3–0.5, 4.6, 4.8, 10.5, 10.6 |
| Sec: мережа/auth/крипта | 1.1, 1.2, 1.5, 2.1–2.13, 6.9, 7.7, 7.8, 10.3 |
| Sec: WASM/FFI/оновлення | 1.3, 1.4, 1.10, 3.1–3.10, 4.1–4.4, 5.1 |
| Sec: supply-chain/CI/секрети | 0.4, 1.5, 1.6, 4.1, 4.5–4.8, 2.8, 2.11 |
| Sec: парсинг/DoS/ігри | 1.7, 1.8, 1.9, 5.1–5.5, 6.1–6.10, 7.1–7.6, 11.1 |
