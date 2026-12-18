# Changelog

## 0.4.0 — UI Evolution

- Пять стилей виджета, размеры S/M/L/Auto и отдельный fallback на Minimal.
- Шесть цветовых схем и три режима цветовой индикации, доступные через настройки.
- Premium Dashboard 2.0 с режимами Compact и Standard, Smart Insights и недельным бюджетом. В подписях расхода, графиков и бюджета используются проценты.
- Settings 2.0 с фиксированным окном, восемью сценариями предпросмотра и применением без перезапуска. Параметры виджета и оформления собраны на одной странице, Smart Monitor находится в «Общих».
- Устранено скрытие виджета при перемещении соседнего элемента вне его области. Подписи используют ClearType. Dual Ring рисует дуги толщиной 2,5 DIP со сглаживанием в физических пикселях.
- Режимы Primary, Selected, All и Custom для мониторов. Если размещение нельзя подтвердить, доступ к Dashboard сохраняется через трей.
- Сохранённые Expanded и Detailed открываются как Standard. Для новых параметров используются Dual Bar M, Classic, Semantic и Primary.
- Версия Windows EXE совпадает с метаданными Cargo. Проверка portable-пакета добавлена в Windows Quality Gate.

[Заметки к выпуску](docs/RELEASE_NOTES.md)

## 0.3.1 — Release packaging

- Синхронизирована версия пакета и lockfile для новой релизной сборки Windows x64.
- Функциональные изменения относительно 0.3.0 отсутствуют.

## 0.3.0 — Smart Monitor

- Обновлена JSON-зависимость serde_json до 1.0.157. [RUSTSEC-2026-0649](https://rustsec.org/advisories/RUSTSEC-2026-0649.html) · [RUSTSEC-2026-0650](https://rustsec.org/advisories/RUSTSEC-2026-0650.html)

- Локальная SQLite-история подтверждённых лимитов с изоляцией по аккаунту и рабочему пространству, сроками хранения 7/30/90 дней и очисткой с подтверждением.
- Прогноз исчерпания, оценка достоверности, скорость, оставшийся бюджет и Usage Pace для окон с подтверждённым началом.
- Расширенная панель 380×520 DIP со ступенчатыми графиками 5H/7D и компактный режим 340×332 DIP.
- Уведомления об исчерпании, сбросе, риске, высоком темпе, всплесках и связи. Индивидуальные переключатели, тихие часы и «Не беспокоить» в контекстном меню.
- Сохранена совместимость со старым TOML. Для истории нужны подтверждённые идентификаторы области в ответах CLI. CLI 0.174.0 не подтверждает начало окна, необходимое для Usage Pace.

## [0.2.1]

- Synchronize package and lockfile version for the next release.
- Harden CI/CD with immutable action references, pinned Rust and early release version validation.
- Improve security reporting and dependency update grouping.

## [0.2.0]

- Previously published release; automated packaging failed because the tag and manifest versions differed. Binary provenance has not been independently verified. Existing tag and assets are unchanged.
