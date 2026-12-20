# Kadrift 3.13 · Quick start / Быстрый старт

## English

1. Extract the Windows x64 archive. Run `Kadrift.cmd` and type or drag the folder containing your own `game_scarlett_master.exe` into the prompt.
2. The path is remembered. Run `Prepare-Shaders.cmd` once if you want to prepare the shader cache before playing.
3. Press **F10** for graphics, controls and pacing. The recommended preset starts at 1080p with FSR upscaling and MVFG 4×. Use **Frame pacing → Frames → Frame generation** to choose 5×, 6×, a lower multiplier or Off during play. The FPS limit, sharpening and performance panel can also be changed live. F10 marks settings that need a render reset or game restart.
4. **F9** cycles compact, expanded and hidden performance panels. The performance panel reappears after you close F10. Base FPS and FPS with generation are separate. The F10 overview labels its FG FPS as an estimate. The expanded view includes a frame-time graph, lows, GPU queue activity, RAM and the DXGI VRAM budget. The budget can be smaller than installed capacity.
5. `Kadrift.cmd` records errors only. `Diagnostics.cmd` collects detailed logs and frame times. New installs keep configuration, saves and cache under `%LOCALAPPDATA%\Kadrift`.

## Русский

1. Распакуйте весь архив Windows x64. Запустите `Kadrift.cmd` и укажите папку со своим `game_scarlett_master.exe`. Папку можно ввести или перетащить в окно CMD.
2. Путь запоминается. Чтобы заранее подготовить кэш, один раз запустите `Prepare-Shaders.cmd`. Язык можно поменять в F10 на вкладке дисплея.
3. **F10** открывает графику, управление и плавность. Рекомендованный профиль начинает с 1080p, FSR и MVFG 4×. В разделе **Плавность → Кадры → Генерация кадров** можно взять 5×, 6×, меньший множитель или выключить генерацию во время игры. Лимит кадров, резкость и отображение панели тоже меняются в игре. F10 отмечает параметры, которым нужна перестройка рендера или перезапуск.
4. **F9** переключает компактную, расширенную и скрытую панели. При закрытии F10 счётчик возвращается в выбранном виде. Реальные FPS и FPS с генерацией показаны отдельно. В обзоре F10 показатель с генерацией помечен как оценка. В расширенной панели есть график времени кадра, показатели просадок, очередь GPU, RAM и бюджет VRAM. Текущий бюджет DXGI может быть меньше физического объёма видеопамяти.
5. `Kadrift.cmd` пишет только ошибки. `Diagnostics.cmd` включает подробные логи и запись времени кадров. При первой установке настройки, сохранения и кэш хранятся в `%LOCALAPPDATA%\Kadrift`.

[Release notes](RELEASE-NOTES.md) · [License](LICENSE)
