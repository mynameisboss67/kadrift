# Kadrift v3.15 · Quick start / Быстрый старт

## English

1. Extract the entire Windows x64 archive and run Kadrift.cmd. At the first launch, enter or drag in the folder containing your game_scarlett_master.exe.
2. F10 opens graphics, frame pacing, language and controls. The maintainer's starting configuration uses 1920×1080, 60 FPS, FSR Balanced, XeSS 5×, early XeLL and Ultra tree quality. Russian is selected on first run. Choose English in F10. Tune individual settings for your machine. F10 identifies changes that require restarting.
3. In F10 → Frame pacing, change the frame generation multiplier or toggle XeLL early input. Restart after changing early input. F9 cycles the performance display and shows base and generated rates separately.
4. The normal launcher records errors. Use Kadrift.cmd -Mode Diagnostics for frame-time logs, Kadrift.cmd -Mode Prepare for shader preparation, or Kadrift.cmd -CpuExperiment to compare foreground pipeline prioritization. On Radeon, the optional mode is in F10 → Graphics → Level of detail → Foliage edges (experimental). It is off by default and takes effect after a restart.
5. The public launcher stores settings, saves and cache under %LOCALAPPDATA%\Kadrift-AMD-Response-Profile.

## Русский

1. Распакуйте весь архив Windows x64 и откройте Kadrift.cmd. При первом запуске укажите папку со своим game_scarlett_master.exe. Папку можно ввести или перетащить в окно CMD.
2. Графика, плавность, язык и управление находятся в F10. Стартовый профиль автора использует 1920×1080, лимит 60 FPS, FSR Balanced, XeSS 5×, ранний ввод XeLL и качество деревьев Ultra. При первом запуске выбран русский язык. Английский доступен в F10. Настройте параметры под свою систему. F10 отмечает изменения, для которых нужно перезапустить игру.
3. В F10 → Плавность можно поменять множитель генерации и переключить ранний ввод XeLL. Для смены режима XeLL перезапустите игру. F9 переключает панель производительности и отдельно показывает базовые FPS и кадры с генерацией.
4. Обычный запуск записывает ошибки. Для замера времени кадров используйте Kadrift.cmd -Mode Diagnostics, для подготовки шейдеров — Kadrift.cmd -Mode Prepare, для сравнения планирования конвейеров — Kadrift.cmd -CpuExperiment. На Radeon режим доступен через F10 → Графика → Детализация → Края листвы (эксперимент). По умолчанию он выключен, изменения применяются после перезапуска.
5. Публичный запуск хранит настройки, сохранения и кэш в %LOCALAPPDATA%\Kadrift-AMD-Response-Profile.

[Release notes](RELEASE-NOTES.md) · [License](LICENSE)
