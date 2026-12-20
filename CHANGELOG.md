# Kadrift 3.13

Based on LARP-AMD amd-4.7.4, commit `b6f894917840c34f46832ac6b3f46abc65f25790`. See [credits](CREDITS.md).

- Integrate LarpCity MVFG, the short-tail presentation option, conservative scheduling and paired mouse-axis delivery. Ship a recommended 4× profile and expose 2× through 6× in F10.
- Integrate current CPU work in command preparation, descriptor handling and resource tracking. Keep GPU memory budgets automatic.
- Provide a direct CMD entry point, F10 settings in English and Russian, and separate counters for real frames and frames with generation.
- Read console profile and budgets from F10 on restart. Separate normal play from diagnostic capture and keep benchmark and profile restore controls.

Texture arrival and frame-time spikes in dense scenes remain open. The experimental storage queue changes are outside this release.
