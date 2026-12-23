# Motivos e respostas — gabztoo/LumeGX-RDNA1 (2026-12-12)

Nada foi postado. São rascunhos para você colar. O que é **fato** vem dos seus docs/CHANGELOG; o que é **hipótese** está marcado.
Não baixei nenhum zip de logs (anexos de usuários); onde a causa exata depende deles, a resposta pede o dado certo.

## Motivos por grupo

### A. Device removed `0x887A0006` — #6, #10(fechada), #12, #21, #22, #26, #29, #32
- **Fato:** `0x887A0004 … no breadcrumbs` NÃO é o motivo; só significa que o DRED estava desligado. O motivo é o `0x887A0006` (GPU travou). Está em `docs/troubleshooting-and-crashes.md` e `docs/faq.md`.
- **Fato:** o hang conhecido da 5700 XT (mesh records, `ExecuteIndirect`) foi resolvido com `LARP_PS_NONUNIFORM_FIRST_LANE` (ligado por padrão no RDNA 1), em `docs/rx5700xt-records-hang.md`. Mas aqui o padrão é outro: cai com 1–12 submissões / 33–277 listas, ou seja, **logo no começo (primeira cutscene)**, e em 5600 XT, 5500 XT e 5700 XT, nas versões 1.0.3 a 1.0.7.
- **Hipótese:** outro efeito/shader que trava o compute dos records (como o `95a773fcf109943d` do #11). Sem DRED não dá para dizer qual. Também pode ser VRAM cheia (6 GB na 5600 XT).
- **Falta:** um log com `LARP_D3D12_DRED=1` e o hash do efeito. Sem ele, mande o mesmo teste do #11 (`LARP_LEAVE_OUT=<hash>`).

### B. `WaterTarget … no host copy of the texture` — #4, #5, #15, #17, #24
- **Fato:** é crash secundário. Um device já removido recusa qualquer textura nova e a da água é a primeira na cutscene (troubleshooting, item C). Versões novas deveriam reportar como `host GPU failure`.
- Causas conhecidas: Windows rodando o jogo na GPU integrada; VRAM curta; **placa fora do alvo**.
- #4 e #15 são **Intel UHD 1 GB** (sem enhanced barriers, como o autor do #15 mesmo diz): não é RDNA 1 e não roda. #5 e #24 são RX 580 2048SP (GCN/Polaris) e #17 é Vega: também fora do alvo (sem RDNA 1, e provavelmente sem os requisitos de D3D12 do runtime).

### C. Crash dentro do interpretador de script do jogo — #7, #8, #19 (+0x3de5030, +0x3de5cea)
- **Fato:** o CHANGELOG (Unreleased) já diz que esses dois offsets são o interpretador de script do título e que o `larp zip-logs` agora inclui os `*.crash.log` do Breakpad (missão, stage, cena animada, posição). Falta isso nos relatos antigos.
- Você respondeu #7 e #8 com "primeira cutscene/shaders", mas esse offset é de script, não de shader: vale corrigir a resposta.

### D. `+0x4da6315` (breakpoint) — #14, #18
- **Fato (memória):** int3 no fixup de ponteiros de recurso do título depois de falha de zlib do dstorage; costuma ser `levels.rpf` danificado no disco local. Pedir verificação dos arquivos.

### E. Outros offsets
- `+0x2279daa` (#9, #20, breakpoint), `+0x23cf683` (#31, write NULL; é o mesmo offset do #6323 do upstream, RX 9070 XT, antes de "LA…"), `+0x577d579` (#27), `+0x7b5799` (#23), `+0x2215c35` (#3).
- **Sem causa conhecida.** #3 você já explicou como watchdog de 30 s do jogo (travou 30 s no loop de frames) e pediu logs/`LARP_STACKS_AT_KILL=1`.

### F. Desempenho / feedback — #2, #13, #16, #27(comentário), #28, #30, #1
- Sem bug: FPS esperado do RDNA 1 (CPU-bound, VRAM). #30 tem 4 GB (RX 5500 4 GB), abaixo do mínimo prático.

### G. Trailer da missão do piloto — #11
- **Fato:** causa era o `95a773fcf109943d` (`MS_VS_TransformD_PositionOnly`, pré-passada de stencil dos interiores) no compute dos records; corrigida na 1.0.5 (você já respondeu). Falta o autor confirmar; pode fechar se confirmar.

---

## Respostas (cole por issue)

**#3** (já respondida; só se o autor voltar)
> Thanks for the report. Could you try 1.0.7 and, if it still happens, attach the logs zip with `LARP_STACKS_AT_KILL=1` set? It will show where each thread was stuck.

**#4, #15** (Intel UHD)
> Thanks for trying. LumeGX targets AMD RDNA 1 (RX 5500/5600/5700 series). An Intel UHD with 1 GB has no enhanced barriers and far too little memory, so the crash on `WaterTarget` is expected and I can't fix it. Closing as out of scope. (#15: translating to legacy Resource Barriers is a big change in the barrier path; if you get a working fork, a PR is welcome, but I can't commit to it.)

**#5, #24** (RX 580 2048SP) e **#17** (RX Vega)
> Thanks. The `WaterTarget` line is the last symptom, not the cause: a GPU that already lost the device refuses the water texture. The RX 580 (Polaris) and Vega are not RDNA 1 and are outside what I can test or fix here, so I can't promise support. If you want to try anyway: set `texture_detail` one level down, `stream_budget = 2500`, make sure Windows runs the game on the dedicated GPU, and attach the zip with `LARP_D3D12_DRED=1`.

**#6, #12, #21, #22, #26, #29, #32** (device removed)
> Thanks for the report. The `0x887A0004 … no breadcrumbs` part is only because the debug data was off; the real reason is `0x887A0006` (the GPU hung). To find which effect hangs it I need one more run, please:
> 1. Set `LARP_D3D12_DRED=1` (More variables in the launcher, or an env var).
> 2. Reproduce, then `Tools > Logs for a bug report > Make zip` and attach it here.
> Also tell me: GPU driver version, `texture_detail`, output resolution, and whether `card memory: full` shows in `play.log`. On 6 GB cards (5600 XT) try `texture_detail` 1 level down and `stream_budget = auto` meanwhile.

(Versão PT, para #6, #22:)
> Valeu pelo relato. O `0x887A0004 … no breadcrumbs` só aparece porque os dados de depuração estavam desligados; o motivo real é o `0x887A0006` (a GPU travou). Pra eu achar qual efeito trava, roda de novo com `LARP_D3D12_DRED=1`, reproduz, gera o zip em `Ferramentas > Logs para relatório de bug` e anexa aqui. Me diga também a versão do driver, o `texture_detail` e a resolução.

**#7, #8, #19** (script do jogo)
> Correction to my earlier answer: this offset is inside the game's own script interpreter, not the shader load. 1.0.x's zip now includes the game's crash log (mission, stage, scene, position). Please update, reproduce, and attach a new zip made with `Tools > Logs for a bug report`, and tell me what mission/scene you were in.

**#9, #20** (`+0x2279daa`)
> Thanks, this is a game breakpoint (`0x80000003`) I can't explain yet. #9: you crashed in the opening cutscene on a 6 GB card with "textures 2 down"; please attach the logs zip from 1.0.7 and the in-game time of the crash. If a second user shows the same offset I'll look at it first.

**#14, #18** (`+0x4da6315`)
> This is the game's resource fix-up failing after a DirectStorage decompression error, usually a damaged `levels.rpf` or a bad read. Please verify the game files (re-copy/re-install the data, check the disk for errors) and try again. If it persists, attach the zip.

**#23, #27, #31** (acessos inválidos soltos)
> Thanks. I can't tell the cause from the address alone. Please attach the zip from "Tools > Logs for a bug report" (it includes the game's crash log) and tell me where in the game it happened. #31: this is the same address another user reported on a different GPU, so it's not specific to RDNA 1. #27: you have a Xeon v4 user at 9 fps in the comments; please also say if the same crash happened on 1.0.6.

**#11** (se não voltou)
> Fixed in 1.0.5 (the compute pass of the interior stencil effect `95a773fcf109943d`). If the trailer no longer closes the game on 1.0.7, I'll close this. Please confirm.

**#13** (IDKPAL: gráficos bons, FPS igual)
> Glad the picture looks better. The frame rate on RDNA 1 is limited by the CPU and mesh-records work, not only by the upscaler. Try `frame_generation = off`, 1080p output with FSR Performance, and `texture_detail` 1 level down. Also post your CPU; an i3/Xeon behaves very differently from a Ryzen 5 5600.

**#16** (respondida pelo usuário; só agradecer)
> Thanks for the settings (FSR balanced + FG 2x, low settings, textures 1 level down). I'll keep them as the reference for 6 GB cards. Let me know about 1.0.7 and the VRAM changes.

**#28** (já respondida) — nada.

**#30** (RX 5500 4 GB, 4–8 fps)
> Thanks for testing. 4 GB is below what the game needs even with streaming at the minimum, so it spills to system memory and the frame rate collapses. Try: `texture_detail` 2 levels down, `stream_budget = 1500`, 720p output with FSR Performance, frame generation off. Expect a few fps; I can't promise more on this card.

**#2, #1** — nada (já tratadas).

---

## Prioridade sugerida
1. Device removed (8 relatos): pedir DRED, é o crash mais comum.
2. Corrigir sua resposta de #7/#8 (script, não shaders) e mandar o `crash.log` do Breakpad.
3. Fechar como fora de escopo: #4, #15 (Intel), #5, #24, #17 (Polaris/Vega).
4. Agrupar #4/#5/#15/#17/#24 e os device removed sob uma issue-guarda-chuva cada.
