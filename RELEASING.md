# Релизный цикл

Проект версионируется по [Semantic Versioning](https://semver.org/lang/ru/): `MAJOR.MINOR.PATCH`.

- **PATCH** — исправления без изменения поведения и интерфейса (например, `0.2.0 → 0.2.1`).
- **MINOR** — обратно совместимые возможности и настройки.
- **MAJOR** — несовместимые изменения CLI, конфигурации или формата пакета.

Версия в `Cargo.toml` — единственный источник для Cargo и `build.ps1`. Она должна совпадать с версией, указанной в начале `README.md`, и с верхним разделом `CHANGELOG.md`. Одна версия и один тег выпускаются один раз; для любых дополнительных изменений после публикации нужен новый выпуск (как минимум PATCH).

## Чек-лист выпуска

1. Начать с `main` (или ветки `feature/...`, `fix/...`, влитой в `main`). Изменения должны быть закоммичены.
2. Поднять версию в `Cargo.toml` (например, `version = "0.2.2"`). При необходимости Cargo обновит `Cargo.lock`.
3. В начале `README.md` обновить строку «Текущая версия», а в таблице конфигурации/проверки — только изменившиеся факты.
4. Добавить в `CHANGELOG.md` новый верхний раздел `## X.Y.Z — YYYY-MM-DD` с понятным списком изменений.
5. Прогнать проверки из корня репозитория:

   ```powershell
   cargo fmt --check
   cargo clippy --all-targets --locked -- -D warnings
   cargo test --locked
   ```

6. Собрать пакет:

   ```powershell
   pwsh -File .\build.ps1
   ```

   Скрипт повторяет тесты, собирает release, создаёт `dist\tme-X.Y.Z-win-x64\` и `dist\tme-X.Y.Z-win-x64.zip` с `SHA256SUMS.txt`.
7. Закоммитить релизные изменения (например, `chore(release): vX.Y.Z`) и влить в `main` через pull request после зелёного CI.
8. Поставить аннотированный тег на коммит `main` и отправить его в GitHub:

   ```powershell
   git tag -a vX.Y.Z -m "vX.Y.Z"
   git push origin main
   git push origin vX.Y.Z
   ```

9. Опубликовать GitHub Release с ZIP-архивом и текстом из CHANGELOG:

   ```powershell
   gh release create vX.Y.Z .\dist\tme-X.Y.Z-win-x64.zip --title "vX.Y.Z" --notes-from-tag
   ```

   Для длинных заметок можно сохранить раздел CHANGELOG во временный файл и передать `--notes-file <файл>` вместо `--notes-from-tag`.
10. Проверить релиз: `gh release view vX.Y.Z`, скачать `tme-X.Y.Z-win-x64.zip` и сверить `SHA256SUMS.txt`.

## Что где хранится

- Git хранит исходники, тесты, документацию, workflow и `CHANGELOG.md`.
- `dist/`, `target/`, `.tools/` и логи в git не попадают (см. `.gitignore`).
- Собранные архивы публикуются как asset GitHub Release, а не коммитятся в репозиторий.
- GitHub Actions (`CI`) на Windows проверяет форматирование, clippy и тесты для push в `main` и pull request.
