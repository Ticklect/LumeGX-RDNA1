# Créditos — LumeGX Vista

O launcher **LumeGX Vista Community** (interface Vista, localização en/es/pt-BR,
Community, Lab, Tools, backups e recuperação) é obra de **dgm21**
(https://github.com/dgm21), publicado em https://github.com/dgm21/LumeGX-Vista
sob GPL-3.0-or-later. Versão incorporada: 3.1.0.

Todo o crédito da interface e das funções do Vista é de dgm21.

Cadeia de origem (conforme o BUILD.md do Vista):
- derivado de gabztoo/LumeGX-RDNA1 v1.0.8-beta.2, baseado em ka1qux/clancy-larp;
- Vista 3.0.4 adapta as mudanças do launcher do PR #37 do LumeGX-RDNA1, de devilchao0
  (skip-intro e colar texto);
- o Lab 3.1.0 referencia o rat-speed de SonicRaT.

Alterações feitas aqui: o Vista substitui o `larp-launcher` (mesmo nome de pacote e de exe);
foi reaplicado o suporte ao Preset K do HelixSR (deps.rs, interior.rs e os textos en/es/pt-BR);
as autoatualizações do Vista vêm de gabztoo/LumeGX-RDNA1 (releases v3.x com LumeGX-Vista-<versão>.exe
e .sha256); o pacote do Lab continua vindo da release v3.1.0 de dgm21/LumeGX-Vista.
Dependências de terceiros: ver THIRD-PARTY.txt do Vista.

Console "PS5 Pro" (página Jogo): usa o preset gráfico PS5 Pro que vem nos arquivos do próprio jogo. O lugar onde
o jogo escolhe o preset e as chaves dos presets vêm do PengVIn (`console_preset.rs`, GPL-3.0), que credita o
build Linux de Hufflez. Os valores de console usados para comparar vêm das tabelas do PengVIn.
