# Kadrift v3.16-pre.1 · Quick start / Быстрый старт

## English

1. Extract the entire Windows x64 archive and run Kadrift.cmd. At the first launch, enter or drag in the folder containing your game_scarlett_master.exe.
2. F10 opens graphics, frame pacing, language and controls. The maintainer's starting configuration uses 1920×1080, 60 FPS, FSR Quality 62.5%, XeSS 5×, early XeLL, Low soft shadows and the game's default tree quality. Russian is selected on first run. Choose English in F10. Tune individual settings for your machine. F10 identifies changes that require restarting.
3. In F10 → Frame pacing, change the frame generation multiplier or toggle XeLL early input. Restart after changing early input. F9 cycles the performance display and shows base and generated rates separately.
4. Normal play runs without log files or frame captures. Use Kadrift.cmd -Mode Diagnostics when collecting frame-time, memory or crash logs, or Kadrift.cmd -Mode Prepare to prepare shaders. CPU pipeline priority is under F10 → Frame pacing → Performance. Foliage edges is under F10 → Graphics → Level of detail. Both experiments default to off and take effect after a restart.
5. The public launcher stores settings, saves and cache under %LOCALAPPDATA%\Kadrift-AMD-Response-Profile.
6. To try the experimental PS5 Pro graphics profile, open F10 → PS5 Pro → Console profile, select it and restart. It has separate graphics settings and uses the same saves. A faster Radeon with at least 12 GiB of VRAM is recommended. The first run with 8 GiB or less uses lighter RT, fog, reflections and vehicle settings.

## Русский

1. Распакуйте весь архив Windows x64 и откройте Kadrift.cmd. При первом запуске укажите папку со своим game_scarlett_master.exe. Папку можно ввести или перетащить в окно CMD.
2. Графика, плавность, язык и управление находятся в F10. Стартовый профиль автора использует 1920×1080, лимит 60 FPS, FSR Quality 62,5%, XeSS 5×, ранний ввод XeLL, мягкие тени Low и качество деревьев по умолчанию. При первом запуске выбран русский язык. Английский доступен в F10. Настройте параметры под свою систему. F10 отмечает изменения, для которых нужно перезапустить игру.
3. В F10 → Плавность можно поменять множитель генерации и переключить ранний ввод XeLL. Для смены режима XeLL перезапустите игру. F9 переключает панель производительности и отдельно показывает базовые FPS и кадры с генерацией.
4. Обычный запуск идёт без файлов логов и записи кадров. Для сбора логов времени кадра, памяти или сбоев используйте Kadrift.cmd -Mode Diagnostics. Для подготовки шейдеров есть Kadrift.cmd -Mode Prepare. Приоритет конвейеров CPU находится в F10 → Плавность → Производительность. Обработка краёв листвы находится в F10 → Графика → Детализация. Оба эксперимента выключены по умолчанию и применяются после перезапуска.
5. Публичный запуск хранит настройки, сохранения и кэш в %LOCALAPPDATA%\Kadrift-AMD-Response-Profile.
6. Чтобы попробовать экспериментальный графический профиль PS5 Pro, откройте F10 → PS5 Pro → Профиль консоли, выберите его и перезапустите игру. Он хранит свои графические настройки и использует общие сохранения. Рекомендуется производительная Radeon с 12 ГиБ VRAM и выше. При первом запуске на карте с 8 ГиБ или меньше профиль облегчает RT, туман, отражения и детализацию машин.

[Release notes](RELEASE-NOTES.md) · [License](LICENSE)
