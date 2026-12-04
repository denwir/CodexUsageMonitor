# Codex Usage Monitor — Development Kit v1.0

[![CI](https://github.com/denwir/CodexUsageMonitor/actions/workflows/ci.yml/badge.svg?branch=main)](https://github.com/denwir/CodexUsageMonitor/actions/workflows/ci.yml) [![Security](https://github.com/denwir/CodexUsageMonitor/actions/workflows/security.yml/badge.svg?branch=main)](https://github.com/denwir/CodexUsageMonitor/actions/workflows/security.yml)

Проект нативного монитора лимитов Codex для Windows 11 x64. Rust 2024, MSVC.

## Реальные лимиты в трее

После release-сборки из корня проекта запустите `./target/release/codex-usage-monitor.exe --tray`. Щелчок по значку открывает панель с двумя окнами лимитов. Если Windows скрыла значок, проверьте меню области уведомлений. `Esc` закрывает панель, `F5` обновляет данные, а выход из приложения доступен в контекстном меню значка.

Приложение запускает `codex app-server` через установленный Codex CLI с действующей авторизацией ChatGPT. Если CLI не найден, укажите путь к `codex.exe` в настройках или в `provider.executable`. Панель показывает состояние соединения, время последнего успешного обновления и время сброса для каждого подтверждённого окна. Тире обозначает неизвестное значение. Устаревшие значения отображаются серым и исчезают по истечении срока хранения.

Окно настроек доступно из контекстного меню значка и кнопки в панели. Кнопка «Сохранить» применяет тему, язык, интервал и пороги в текущем сеансе. Конфигурация записывается в выбранный TOML-файл или в `%LOCALAPPDATA%\CodexUsageMonitor\config.toml`. Флаг `--portable` выбирает доступный для записи файл рядом с EXE. Автозапуск и уведомления включаются отдельными флажками.

В режиме Auto Dual Bar ищет свободное место внутри панели задач справа от группы приложений, затем слева от примыкающих к группе кнопок Windows. При наведении фон подсвечивается, а щелчки проходят к Windows. Панель с подробностями открывается через значок в трее. Режим Tray показывает только значок.

## Консольная проверка

В терминале со stable Rust `x86_64-pc-windows-msvc`, MSVC Build Tools и Windows SDK выполните `cargo run --locked -- config.example.toml`. Консоль выводит демонстрационные 5H и 7D. Путь к TOML можно опустить, чтобы прочитать `%LOCALAPPDATA%\CodexUsageMonitor\config.toml` или взять настройки по умолчанию. Ход разработки описан в [docs/STATUS.md](docs/STATUS.md).

`cargo run --locked -- --live config.example.toml` делает один запрос реальных лимитов через установленный Codex CLI с существующей авторизацией ChatGPT. Для явного выбора CLI укажите путь к `codex.exe` в `provider.executable`. При ошибке или отсутствии CLI команда выводит диагностику и завершает работу с ненулевым кодом. Тире означает, что провайдер не подтвердил это окно.

## Запуск разработки
1. Установить Rust stable через rustup, Visual Studio Build Tools (Desktop development with C++, Windows SDK), Codex CLI.
2. Распаковать комплект в новый каталог, открыть его как проект в Codex Desktop. Выполнить `git init` при необходимости.
3. Передать Codex содержимое START_PROMPT.md. Сначала выполнить этап M0 и согласовать результаты.
4. После каждого этапа проверять тесты и изменения в Git. Не публиковать репозиторий без согласования.

## Документы
AGENTS.md — правила; SPEC.md — требования; ARCHITECTURE.md — архитектура; UI_SPEC.md и design/tokens.json — дизайн; ROADMAP.md — этапы; TEST_PLAN.md — приёмка; START_PROMPT.md — запуск; PROTOCOL.md — проверка источника данных; config.example.toml — проект конфигурации.

Приоритет: безопасность и корректность SPEC, затем UI_SPEC для визуальных решений. При противоречии остановить затронутую работу и описать вопрос. Все показатели производительности — цели, не измеренные результаты. API Codex и размещение виджета требуют проверки на реальной Windows. Ссылки на документацию — отправные точки, не подтверждение актуальной версии.

## CI/CD

CI проверяет форматирование, Clippy, тесты и release-сборку на Windows x64; smoke-тест использует демонстрационные данные. EXE доступен в Actions → Artifacts. Security проверяет Cargo.lock на известные уязвимости. Dependabot еженедельно предлагает обновления. Для релиза после ручной проверки Windows и согласования версии создайте тег v<версия Cargo.toml>: Release соберёт ZIP и SHA256 и создаст черновик релиза. Опубликуйте его вручную после проверки. Codex CLI и авторизация не нужны для CI.
