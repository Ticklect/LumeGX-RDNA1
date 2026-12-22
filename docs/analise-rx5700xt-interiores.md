# RX 5700 XT · iluminação interna e tempo de quadro

## 14/12/2026 · investigação dos 18 FPS da madrugada

**A versão antiga também ficou abaixo de 18 FPS.** A maior diferença observada com o mesmo executável e perfil ocorreu entre C e E. A carga da cena, o tempo de geometria, a espera por envios e a pressão de memória mudaram juntos. A comparação anterior de 4,09 com 13,32 ms de espera não isolou a versão.

| Rodada | Versão e DLSS | Janelas | Chamadas/quadro | FPS reais | GPU gráfica (ms) | Espera por envio (ms) | CPU do sistema | RAM livre (MiB) |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| A | Antiga Qualidade | 17 | 6062 | 14,46 | 53,49 | 8,09 | 89% | 452 |
| B | Atual Qualidade | 17 | 7312 | 13,00 | 60,85 | 7,40 | 90% | 1855 |
| C | Atual Balanceado | 17 | 3204 | 20,18 | 33,20 | 8,15 | 81% | 1681 |
| D | Antiga Balanceado | 16 | 6460 | 10,43 | 62,03 | 27,98 | 97,5% | 481 |
| E | Atual Balanceado | 16 | 8484 | 10,60 | 74,63 | 19,42 | 94% | 337 |

No mesmo perfil atual em Balanceado, a computação das malhas emuladas passou de 2,96 ms em C para 13,02 ms em E. O desenho dessas malhas passou de 2,09 para 9,99 ms. Esses tempos já entram no total gráfico. A espera entre o fechamento da lista e a chamada do jogo para executá-la passou de 3,48 para 17,98 ms. Mesmo C teve uma pausa isolada de 1639 ms. A CPU do processo em duas amostras de 19 s em E atingiu cerca de 84% e 79% da capacidade do PC. Não foi possível atribuir a queda a um aplicativo externo específico.

### Limites da comparação

O teste das 1h19 de 13/12 com 18,09 FPS em 28 janelas entre 4500 e 5999 chamadas usou o executável 139D2ABA1960. O backup associado ao launcher da madrugada é A35F5E21E5F3. O log da partida das 5h não foi preservado. O perfil das 2h27 indicava Balanceado sem geração e o da tarde registrava FSR 2×. A configuração efetiva das 5h permanece incerta.

Os testes A a C ocorreram na madrugada de 14/12, D e E após o meio-dia. As cópias continham apenas o slot de história manual das 5h45, perfil e preferências. A mesma sequência de entrada não fixou câmera e simulação. O perfil usou lote 32, cinco workers de renderização, quatro de leitura, LOD 0,5, tráfego e pedestres a 50%, sem geração de quadros. Os efeitos implementados diferem entre versões. O launcher atual 291A01792CC0 permaneceu em Qualidade.

As janelas de aproximadamente 5 s terminaram entre 26 e 112 s após a primeira mensagem de luz ambiente, com pelo menos 1500 chamadas. FPS usa quadros sobre tempo acumulado, estimado pelo tempo médio arredondado na versão antiga. Demais valores são medianas. A comparação sem repetir janelas exigiu até 6 s de diferença na partida e até 5% de diferença nas chamadas. A e B não tiveram pares. D e E tiveram três, com 13,34 e 11,50 FPS respectivamente. A diferença sugere investigar uma regressão, mas a RAM disponível também caiu de 500 para 258 MiB nesses pares. B e E tiveram só um par. Nenhum desses contrastes permite quantificar isoladamente o custo da atualização ou do DLSS.

Logs em D:\GTA 6\larp-test\indirect-20261211, pastas night14a a night14e. O roteiro encerrou as instâncias de teste após o prazo de saída, código −1. Os mesmos 30 shaders sem tradução aparecem nas cinco sessões. Nenhum erro de remoção do dispositivo foi registrado. Os hashes do launcher.ini, do executável instalado e dos 33 arquivos do perfil permaneceram iguais.

## 14/12/2026 · preparação de comandos nas cenas pesadas

**Mantive o executável `291A01792CC0` e o perfil do launcher.** Em 45 janelas pesadas de duas sessões, nenhuma atingiu 25 FPS. A especialização reduziu o tempo de preparação na GPU, mas o efeito no quadro inteiro variou entre as sessões.

A versão isolada `164DF9659E97` testa [uma especialização para um registro de malha](../crates/larp-gpu/src/indirect/scalar.rs) com `LARP_MESH_SCALAR=alternate`. O shader usa uma thread por grupo e dispensa a redução de 64 posições e as duas sincronizações internas. O gravador da CPU mantém o pipeline, a assinatura e os dois buffers comuns durante o lote. Os limites de contagem, o orçamento atômico, o formato de 48 bytes e as barreiras entre etapas permanecem. Se a compilação falhar, o programa usa a preparação comum.

### Comparação com medição da fila

| scalar14a · 8 pares | Desenhos/quadro | FPS reais | Fila gráfica | Preparação de argumentos | Espera por envio | P95 | P99 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Referência | 4844 | 14,27 | 49,44 ms | 1,640 ms | 12,54 ms | 99,90 ms | 195,85 ms |
| Especialização | 4858 | 14,70 | 48,69 ms | 1,364 ms | 12,86 ms | 84,35 ms | 213,25 ms |

A preparação economizou 0,299 ms na mediana das diferenças entre pares. Houve melhora de FPS em seis pares e de P95 em seis. A mediana da espera por envio variou pouco entre os grupos. O aumento do P99 agregado pede cautela. Entre todas as 27 janelas pesadas, a média foi 13,88 FPS. Nas cinco acima de 6 mil desenhos, foi 12,38 FPS, com medianas de 52,2 ms de trabalho gráfico e 17,8 ms à espera de envios. O trabalho gráfico sozinho ultrapassou os 40 ms da meta.

A janela com o maior intervalo entre quadros (666,6 ms, especialização ativa, 5650 desenhos) ficou fora dos pares por diferença de carga. Nessa janela, 30,8 dos 33,2 ms médios à espera de envios ocorreram entre fechar listas e o jogo pedir sua execução. A amostra do Windows mais próxima registrou 97% de CPU, 1241 MiB disponíveis e 677 leituras de páginas por segundo no sistema. Essas métricas não identificam qual processo causou as leituras nem explicam isoladamente a travada.

### Comparação sem medição detalhada da GPU

| Sessão e variável | Pares | FPS de referência | FPS com a opção | P95 de referência | P95 com a opção |
| --- | ---: | ---: | ---: | ---: | ---: |
| scalar14b · preparação das malhas, carga leve | 5 | 19,72 | 18,48 | 57,6 ms | 60,5 ms |
| scalar14b · filtro de CPU, carga leve | 15 | 18,10 | 18,15 | 67,0 ms | 62,1 ms |
| scalar14c · preparação das malhas, carga pesada | 3 | 14,12 | 13,89 | 85,5 ms | 90,9 ms |

Em B, nenhuma janela após o aquecimento chegou a 4500 desenhos. Os dados de B na tabela usam o recorte separado a partir de 1500 desenhos. O filtro já existente em [bindhead.rs](../crates/larp-gpu/src/bindhead.rs) evita repetir a aquisição do bloqueio e a consulta do mesmo objeto em uma lista. O ganho em B foi pequeno e o P99 passou de 176,5 para 203,0 ms.

Em C houve 18 janelas pesadas, com 13,35 FPS no conjunto e 12,19 FPS nas nove com pelo menos 6 mil desenhos. A CPU do sistema atingiu 92% na mediana. A preparação especializada venceu em dois dos três pares em FPS e em um no P95. O filtro de CPU ficou sem pares pesados de carga comparável. Esse conjunto não permite confirmar um ganho consistente. A entrada automática pressionou A a cada dois segundos até 100 s em A e B e 132 s em C.

### Método e integridade

As três partidas usaram cópias independentes do save, DLSS Qualidade, geração de quadros desligada, lote 32, pré-carga seletiva, tráfego e pedestres em 50%. O log confirmou as sombras de contato, reflexos em 0,65 e brilho em 1. Não houve comparação visual pixel a pixel.

Cada janela dura cerca de cinco segundos. Entram as que terminaram após 21 s desde a ativação da luz ambiente e antes de 210 s em A, 230 s em B ou 197 s em C, com pelo menos 4500 desenhos por quadro. Os pares exigem menos de 5% de diferença no número de desenhos. A especialização alternou a cada duas janelas, com pares espaçados de 9 a 12 s. Em B e C, o filtro de CPU alternou a cada quatro janelas, com pares espaçados de 18 a 24 s. Para cada opção, a outra ficou igual nos dois lados do par. A ordem original seguida da variante é fixa. O número de desenhos não controla mudanças de câmera, conteúdo e atividade do sistema. FPS usa quadros totais sobre tempo total. Os demais tempos são medianas das janelas. P95 e P99 menores são melhores.

O teste de leitura na RX 5700 XT comparou os 12 valores de cada comando para duas séries de 23 registros com alocações ordenadas, incluindo contagem zero, entrada inválida, falta de espaço, limite exato e excesso de orçamento. O teste passou. A suíte gráfica selecionada passou nos 70 testes executados e ignorou 14, incluindo esse teste de placa executado separadamente. A rodada específica de comandos indiretos passou nos cinco testes, incluindo os de placa. No código final, a consulta à memória compartilhada no caminho comum ficou após o retorno das threads inativas, na posição original. Os testes de placa foram repetidos após esse ajuste. As três sessões em jogo usaram o executável isolado anterior a esse ajuste.

Os logs de `scalar14a`, `scalar14b` e `scalar14c` estão em `D:\GTA 6\larp-test\indirect-20261211`. As três rodadas registraram os mesmos 30 shaders sem tradução da referência, sem erro de dispositivo, esgotamento do anel ou falha de compilação da especialização. O roteiro encerrou apenas as instâncias de teste após o prazo de fechamento, com código −1. A verificação do launcher confirmou o perfil original. Os hashes do executável, INI e 33 arquivos do perfil, incluindo saves, continuaram iguais.

## 14/12/2026 · fila gráfica e tamanho dos lotes

**Mantive o launcher com lotes de 32, pré-carga seletiva e o executável `291A01792CC0`.** Nos seis pares pesados sem contadores detalhados, o aumento para 64 piorou a média de 15,23 para 14,68 FPS e o P99 de 155,1 para 205,0 ms. Nenhuma das 89 janelas válidas nas três sessões atingiu 25 FPS.

### Comparações na mesma partida

| Sessão e opção | Pares | Desenhos/quadro | FPS reais | Fila gráfica (ms) | P95 (ms) | P99 (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| counters14a · contador compartilhado | 10 | 5216 | 15,78 | 49,65 | 83,45 | 179,65 |
| counters14a · contadores por lista | 10 | 5192 | 15,72 | 49,44 | 79,95 | 156,20 |
| batch14a · 32 | 13 | 4857 | 15,68 | 48,42 | 80,10 | 140,30 |
| batch14a · 64 | 13 | 4797 | 15,89 | 47,58 | 76,40 | 112,50 |
| batch14b · 32 | 10 | 4930 | 17,12 | — | 74,55 | 155,10 |
| batch14b · 64 | 10 | 4905 | 17,21 | — | 73,90 | 139,85 |

As opções alternaram a cada duas janelas de aproximadamente 5 s. Os pares ligam uma janela original à segunda seguinte com intervalo de 9 a 12 s e menos de 5% de diferença em desenhos por quadro. As janelas terminaram após os primeiros 21 s da luz ambiente e tinham ao menos 1500 desenhos por quadro. As sessões duraram 160, 186 e 186 s após a luz ambiente. FPS usa quadros totais sobre tempo total. As demais colunas mostram medianas das janelas pareadas. Só as duas primeiras rodadas instrumentaram a GPU e a espera pelos envios.

**Contadores por lista.** A versão de teste `C079DC68BCAA` usa [32 contadores independentes](../crates/larp-gpu/src/indirect/cursors.rs) no espaço livre do buffer de 256 bytes do orçamento indireto. A inicialização usa a mesma operação que já zera o orçamento. Nos pares medidos isso evitou 192,7 despachos de reinicialização e respectivas barreiras por quadro. A preparação dos argumentos passou de 1,876 para 1,740 ms. O resultado no quadro completo não compensou ativar a opção. A variável `LARP_MESH_LOCAL_COUNTERS` fica desligada por padrão. A suíte selecionada passou com 64 testes e 13 ignorados. A rodada específica executou os dois testes de contadores, incluindo leitura de volta na RX 5700 XT com 35 lotes por gravação e duas gravações da mesma lista.

**Tamanho dos lotes.** Na versão de teste `F0D7E3951AA4`, apenas o limite alternou e os contadores locais ficaram desligados. Em batch14a os lotes por quadro passaram de 175,2 para 135,2. A computação de malhas passou de 5,87 para 5,53 ms. A fila gráfica ainda excedeu os 40 ms disponíveis a 25 FPS. Em batch14b, sem o perfil detalhado, a melhor janela chegou a 21,82 FPS. Uma divisão exploratória abaixo de 3500 desenhos mostrou 20,00 e 21,06 FPS nos quatro pares leves, com vantagem de 64 nos quatro. Nos seis pares pesados, em torno de 4980 desenhos, 32 venceu em cinco. O teste não sustenta adotar 64 para toda a partida.

As três sessões usaram cópias independentes do save com DLSS Qualidade, geração desligada e ambas as densidades em 50%. Os logs confirmaram sombras de contato, reflexo em 0,65 e brilho em 1. Não houve aviso de esgotamento do anel, erro de dispositivo ou novo hash com falha de tradução. O teste não comparou pixels. O roteiro encerrou os processos de teste após o prazo de fechamento, com código −1. Os 33 arquivos originais e os hashes do executável e INI do launcher ficaram inalterados. Os logs estão em `D:\GTA 6\larp-test\indirect-20261211` nas subpastas da tabela.

## 14/12/2026 · parâmetros de computação das malhas

**O launcher permanece em `291A01792CC0` com a pré-carga seletiva.** O experimento de parâmetros ficou desligado. A versão isolada `67D8A7E575EA` omite a primeira configuração da assinatura e dos argumentos de computação durante a captura de malhas adiadas. A execução do lote continua enviando esses parâmetros, e a captura mantém inválida a assinatura da lista para a próxima execução imediata. O [teste em D3D12](../crates/larp-gpu/src/draw/capture_roots.rs) conferiu a saída de um comando anterior e dos dois conjuntos capturados. Ele passou, assim como 63 testes selecionados em outra execução, com 12 ignorados.

Em ambas as rodadas, `LARP_MESH_CAPTURE_ROOTS=alternate` mudou o modo a cada duas janelas de cerca de 5 segundos. A pré-carga seletiva, a iluminação, o DLSS em Qualidade e ambas as densidades em 50% permaneceram fixos. O teste excluiu os primeiros 21 s após a luz ambiente. Os pares comparam uma janela original à segunda seguinte, de 9 a 12 s depois, com diferença de até 5% de desenhos e pelo menos 1500 desenhos por quadro. A média de FPS pondera o tempo e os demais valores são medianas das janelas. P95 e P99 em ms.

| Rodada | Pares | Captura | Desenhos/quadro | FPS | P95 | P99 | Espera pelo envio |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: |
| roots14a, 178 s | 5 | Desligada | 7611 | 12,01 | 122,3 | 186,8 | — |
| roots14a, 178 s | 5 | Ligada | 7669 | 12,25 | 107,1 | 169,6 | — |
| roots14b, 166 s com contadores | 8 | Desligada | 3894 | 17,64 | 70,45 | 131,3 | 7,28 ms |
| roots14b, 166 s com contadores | 8 | Ligada | 3887 | 17,12 | 82,15 | 174,8 | 9,33 ms |

O P95 caiu em 5 de 5 pares na primeira rodada e em 3 de 8 na segunda. A fila gráfica levou 43,49 e 43,32 ms nos pares instrumentados. Nenhuma das 58 janelas elegíveis atingiu 25 FPS. A mudança não mostrou melhora consistente e os testes usaram cargas distintas entre rodadas. A RAM residente manteve-se perto de 8,2 GiB em ambas. Não houve novos avisos de tradução em comparação à referência, e os hashes dos 33 arquivos do jogador permaneceram iguais.

## 14/12/2026 · RAM e espera pelo envio de comandos

**Pré-carga seletiva ativada no launcher para reduzir a RAM e a espera inicial. Não houve evidência de 25 FPS estáveis.** O executável testado e instalado tem SHA-256 iniciado por `291A01792CC0`. O launcher recebeu apenas `LARP_PIPELINE_SELECTIVE=1` na opção `extra`. A pasta `target/launcher-backups/before-wait14-f579698c` guarda o executável anterior, seus símbolos e o INI original. Remover essa variável da opção `extra` restaura a pré-carga completa na próxima abertura. (Desde a 1.0.11 a variável não existe mais: a pré-carga é sempre completa.)

A [mudança](../crates/larp-gpu/src/pipeline/make.rs#L1153) consulta o histórico de desenhos antes de carregar os shaders de cada descrição armazenada. Mantém os pipelines de computação e de preparação persistente de materiais, além dos gráficos e variantes de máscara já usados. Os demais são criados na primeira solicitação, que espera pela compilação. O modo exige ao menos 200 entradas de histórico, espera integral disponível e ausência de limite positivo em `LARP_PIPELINE_WAIT_MS`. Um local novo pode exigir compilação no primeiro uso.

O teste usou uma compilação isolada do perfil anterior, com a proteção do pré-passe de espelhos da RX 5700 XT, o diagnóstico de envio e a mudança de pré-carga. O agrupamento experimental de malhas permaneceu desligado. A e B mediram os envios com `LARP_CARD_TIMES=1` e `LARP_SUBMIT_GAPS=1`. C e D inverteram a ordem e desligaram esses contadores. O roteiro de menu de C terminou 24 s antes do de D para compensar a diferença de carregamento. Os testes usaram uma cópia independente do mesmo save por sessão e um cache de teste compartilhado, separado do cache do jogador.

| Rodada | Pré-carga | Espera inicial | RAM residente em jogo | RAM livre no sistema | Desenhos/quadro | FPS reais | P95 / P99 em ms | Maior pausa |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| wait14a | Completa | 36,31 s | 9412 MiB | 495 MiB | 7121 | 12,66 | 113,65 / 152,6 | 569 ms |
| wait14b | Seletiva | 12,57 s | 8516 MiB | 1551 MiB | 2693 | 18,78 | 62,6 / 133,6 | 392,9 ms |
| wait14c | Seletiva | 15,03 s | 8188 MiB | 1935 MiB | 4625 | 14,04 | 89,3 / 172,9 | 3490,6 ms |
| wait14d | Completa | 32,19 s | 9222 MiB | 870 MiB | 2329 | 18,45 | 62,7 / 150,5 | 658,5 ms |

As 69 janelas válidas terminaram entre 21 e 110 segundos após a primeira aplicação da luz ambiente, com ao menos 1500 desenhos por quadro. FPS usa quadros totais divididos pelo tempo total. Memória, desenhos e percentis são medianas por janela. A espera inicial corresponde ao contador `held_ms`. A memória residente representa o conjunto de trabalho do processo, incluindo páginas compartilhadas. Antes da partida, de 5 a 20 s após a pré-carga, as medianas foram 5987, 4862, 4735 e 6032 MiB em A, B, C e D. A economia se repetiu antes da divergência de cenas.

Nenhum par A/B ou D/C teve diferença de até 5% em desenhos por quadro. A maior média em uma janela de aproximadamente cinco segundos foi 21,0 FPS. Na sessão C, removendo só o intervalo de 3490,6 ms e o quadro correspondente, a média passaria a 14,60 FPS. Nenhuma sessão registrou espera individual de compilação em jogo de 250 ms ou mais. A causa da pausa continua indeterminada.

### Esperas da GPU

Nas amostras instrumentadas, a mediana da fila gráfica foi 62,07 ms em A e 35,05 ms em B. A espera por comandos ainda não enviados teve medianas de 14,99 e 8,28 ms. Somando as durações médias das etapas por janela, 61% e 54% dessa espera ocorreram entre fechar as listas e o jogo solicitar sua execução. Cerca de 30% e 32% ficaram sem atribuição. A mediana de espera na aquisição do bloqueio de envio ficou abaixo de 0,08 ms em ambas. Esses números localizam atrasos e não demonstram ganho de sincronização. Antecipar o envio sem a solicitação do jogo poderia violar dependências de dados.

### Verificação

Passaram 44 testes selecionados e cinco ficaram ignorados. As quatro sessões registraram os mesmos 30 hashes de shaders com avisos de tradução, sem novo erro de dispositivo. Todas confirmaram sombras de contato, reflexo 0,65 e brilho 1 em 1280×720 internos. Mantive DLSS Qualidade via HelixSR, saída 1920×1080, geração desligada e as duas densidades em 50%. Não foi feita comparação visual pixel a pixel. O roteiro encerrou apenas suas próprias sessões após o prazo de fechamento, com código −1. Os hashes dos 33 arquivos originais de saves e configurações permaneceram iguais. O teste a seco do launcher confirmou a nova variável e o perfil gráfico. Os registros ficam nas pastas `wait14a` a `wait14d` em `D:\GTA 6\larp-test\indirect-20261211`.

## 13/12/2026 · preparação da geometria emulada na GPU

O experimento `LARP_MESH_PACK` reúne até oito chamadas consecutivas de preparação dos argumentos indiretos da malha. A mudança preserva a ordem dos desenhos e das execuções de computação. Cada item mantém seu deslocamento, limite de grupos, número de vértices, bytes por grupo e contagem opcional. O [agrupamento](../crates/larp-gpu/src/draw.rs#L426) exige buffers de origem e contagem comuns. Quando a representação não comporta um item ou o pipeline não está disponível, ele segue pelo caminho individual. O [shader de preparação](../crates/larp-gpu/src/indirect.rs#L49) reaproveita as verificações do orçamento de trabalho e de capacidade do anel. O teste não altera a tradução dos shaders do jogo.

O modo padrão é desligado. Em uma compilação com a mudança, `LARP_MESH_PACK=1` habilita o agrupamento e `LARP_MESH_PACK=alternate` alterna o modo a cada duas janelas de medição. O [teste D3D12](../crates/larp-gpu/src/indirect/pack/tests.rs) confere os argumentos dos dois caminhos e a alocação de regiões alinhadas e disjuntas. Na árvore de desenvolvimento passaram 68 testes selecionados, além dos dois testes específicos em uma execução separada, com o teste de GPU habilitado. O teste de validação de parâmetros também faz parte dos 68.

### Comparação com o mesmo executável

O executável de teste `1BB7194589CC` usa uma cópia isolada da base do launcher com a alteração de geometria. A árvore de desenvolvimento inclui ainda verificações explícitas de alinhamento, a contagem de diagnósticos e a integração com a reutilização dos comandos de preparação. Cada rodada usa uma cópia do save, cache de teste, RX 5700 XT, DLSS Qualidade via HelixSR, 1280×720 internos, 1920×1080 de saída, geração desligada e lotes de 32. Tráfego e pedestres ficaram em 50% nas configurações. O log registra sombras de contato, reflexos em 0,65 e brilho em 1. Os testes comparam argumentos e tempos, sem comparação visual pixel a pixel.

As janelas de aproximadamente cinco segundos terminam após os primeiros 21 segundos da luz ambiente e têm pelo menos 1500 desenhos por quadro. Cada janela original é pareada com a segunda janela seguinte, com o modo ativo, intervalo de 9 a 12 segundos e diferença de até 5% em desenhos por quadro. A cena varia durante o teste. FPS é a soma dos quadros dividida pelo tempo total. P95 e P99 são medianas dos percentis de tempo entre apresentações de cada janela.

| Rodada | Agrupamento | Pares | Desenhos por quadro (mediana) | FPS | P95 (ms) | P99 (ms) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| mesh25ab, com contadores | Desligado | 13 | 3775 | 14,58 | 88,9 | 177,0 |
| mesh25ab, com contadores | Ligado | 13 | 3796 | 13,85 | 93,6 | 215,5 |
| mesh25real, sem contadores detalhados | Desligado | 8 | 4204 | 15,66 | 73,75 | 112,7 |
| mesh25real, sem contadores detalhados | Ligado | 8 | 4157 | 16,49 | 68,15 | 117,3 |

Na rodada de 175 s com `LARP_CARD_TIMES=1`, o agrupamento evitou 83,32% das chamadas de preparação dos registros, cerca de 2186 por quadro. O tempo mediano da etapa ficou em 1,764 ms antes e 1,767 ms depois. A computação das malhas levou 4,58 e 4,68 ms e o desenho 3,80 e 3,73 ms. A fila gráfica ocupou 47,62 e 47,87 ms, acima dos 40 ms disponíveis a 25 FPS. As esperas por comandos ainda não enviados foram de 13,89 e 15,47 ms. O orçamento de tempo também inclui outras etapas e essas medições não devem ser somadas entre filas.

Houve um intervalo de 2708,6 ms entre apresentações com o agrupamento ligado. Na mesma janela, a fila gráfica esperou até 2656,9 ms por comandos ainda não enviados. A causa do atraso no envio permanece indeterminada. As medianas de memória física disponível no sistema foram 557 e 516 MiB. Mesmo excluindo o par com a pausa, a média foi de 14,60 e 14,31 FPS.

Na rodada de 155 s sem os contadores detalhados, a diferença mediana entre os oito pares foi de +0,08 FPS. A média dos pares foi influenciada por uma pausa de 983,3 ms no caminho original. Retirando o par com a pausa, os sete restantes renderam 16,39 e 16,60 FPS. No conjunto completo de 13 janelas por modo, sem pareamento, os resultados foram 16,87 e 16,91 FPS. A melhor janela de cinco segundos chegou a 20,94 FPS, no modo original. As chamadas de preparação caíram 83,16% nos pares, com ganho inconsistente no quadro completo.

**Decisão para o launcher** — manter a versão `F579698CC819` e o perfil vigente. Nenhuma janela válida alcançou 25 FPS. As duas sessões foram encerradas pelo roteiro ao fim do intervalo, com código de saída −1 após o prazo de fechamento. Não houve erro de dispositivo, esgotamento do anel ou falha de compilação do shader nos logs. Os 33 arquivos originais de saves, armazenamento e configurações conservaram seus hashes. Os registros estão em `D:\GTA 6\larp-test\indirect-20261211\mesh25ab` e `mesh25real`.

## 13/12/2026 · orçamento de 40 ms por quadro

**O agrupamento reduziu o custo de preparar buffers, sem ganho confirmado de FPS.** O launcher conserva o executável `F579698CC819`. O teste usou a RX 5700 XT, DLSS em Qualidade via HelixSR, geração desligada e cópias independentes do save. Os registros de iluminação mostram 1280×720 internos, sombras de contato, reflexo em 0,65 e brilho em 1.

Em `fps25prof`, a fila gráfica ocupou 55,87 ms na mediana de dez janelas entre 21 e 96 segundos após a primeira aplicação da luz ambiente, com 6600 a 7300 chamadas de desenho por quadro. Essa etapa já excedeu os 40 ms correspondentes a 25 FPS. Os contadores detalhados também consomem tempo. Essa rodada serve para localizar custos e não para comparar FPS com as demais.

### Preparação dos buffers

A versão de teste `629C59C615CB` guarda os extremos dos intervalos usados em cada cópia de memória. Quando a geometria muda, a atualização mantém as contagens de referências aos extremos, inclusive em intervalos repetidos. A cada 30 passagens no experimento, o código compara o resultado com a leitura das duas árvores. A marca de atualização de uma cópia sem rastreamento de escrita passa a ter a vida útil da própria cópia. A versão agrupada registra os pedidos de atualização de uma lista sob o mesmo bloqueio. Os buffers continuam sendo atualizados a cada quadro.

O modo experimental está em [draw.rs](../crates/larp-gpu/src/draw.rs), [heap_ranges.rs](../crates/larp-gpu/src/draw/heap_ranges.rs), [host.rs](../crates/larp-gpu/src/host.rs) e [shadow.rs](../crates/larp-gpu/src/shadow.rs). Na árvore principal, `LARP_HEAP_BATCH=1` ativa o agrupamento. Sem a variável, o caminho de referência mantém a verificação dos extremos pelas árvores. Ambos usam a marca por cópia. `LARP_HEAP_BATCH_WINDOW=N` alterna o caminho a cada N relatórios de FPS e registra o custo em nanossegundos. A compilação de diagnóstico mantém o registro individual.

| Sessão | Pares | Preparação de referência | Agrupada | FPS de referência | FPS agrupado |
|---|---:|---:|---:|---:|---:|
| `fps25ab` | 10 | 5,69 ms | 3,48 ms | 12,60 | 12,27 |
| `fps25ba` | 13 | 6,96 ms | 3,85 ms | 19,43 | 19,16 |

Em A/B, N foi 2 e cada janela de referência foi pareada com a segunda janela seguinte, após 9 a 12 s. Em B/A, N foi 1 e cada janela agrupada foi pareada com a seguinte, após 4 a 6,5 s. Só entraram janelas com pelo menos 1500 desenhos, terminadas entre 21 s e o fim planejado da coleta e com diferença de carga até 5% no par. O custo é a mediana das médias por passagem e o FPS é a soma dos quadros dividida pela duração total das janelas selecionadas. As cenas diferiram entre as rodadas.

O custo caiu em todos os 23 pares. Nenhuma janela elegível atingiu 25 FPS e houve uma pausa de 1082,6 ms durante o agrupamento na primeira sessão. A medição não identifica a causa desse pico. A versão experimental usa uma cópia isolada da base instalada e permite a alternância. Na árvore principal o agrupamento ficou desligado por padrão.

### Densidade na cópia do save

Na sessão `fps25density`, o executável instalado foi iniciado com `traffic_density` e `crowd_density` em 25% no arquivo da cópia. A medição não confirma quantos veículos ou pedestres realmente apareceram. De 21 a 123 s, as 20 janelas com pelo menos 1500 desenhos tiveram média de 16,99 FPS. A melhor atingiu 20,22 FPS. Nas nove abaixo de 3000 desenhos a média foi de 19,28 FPS e nas onze restantes de 15,12 FPS. Não houve uma comparação com percurso idêntico na rua. As configurações do jogador permanecem em 50%.

Na base isolada passaram 58 testes selecionados, com oito ignorados. Na árvore principal passaram 67, com dez ignorados. Os testes exercitam desenho, cópias de memória e pipelines. O teste de intervalos verifica 4000 trocas de referência, inclusive com extremos repetidos. Não houve divergência de limites nas sessões alternadas. Os logs ainda registram avisos de leitura de memória pertencente à GPU, também vistos nas versões anteriores. O executável, a configuração do launcher e os 33 arquivos de save e preferências verificados mantiveram os hashes originais.

## 13/12/2026 · uso de CPU e memória na preparação gráfica

O executável `F579698CC819` guarda o resultado completo de cada pipeline em uma alocação separada apenas quando precisa mantê-lo. A fila de gravação compartilha os shaders já carregados. O gravador usa um buffer de 256 KiB e reaproveita o índice da abertura quando possível. O caminho anterior permanece disponível se a gravação começar antes do índice estar pronto. O cache de teste já tinha 197.665.428 bytes de shaders e 60.549.375 de receitas. O reaproveitamento evita reler e processar esses dois arquivos na primeira gravação.

As sete aberturas prepararam 98.854 pipelines e 13.751 variantes. O intervalo vai da mensagem de espera por todos os pipelines até a liberação da entrada. O tempo de CPU soma o trabalho das threads do processo, em segundos. A RAM residente é o conjunto de trabalho do processo ao terminar a espera, incluindo páginas compartilhadas. Os valores interpolam as amostras do processo mais próximas dos dois eventos.

| Rodada | Executável | Espera | CPU | RAM residente |
|---|---|---:|---:|---:|
| cpu13a | Original | 37,32 s | 94,58 s | 5686 MiB |
| cpu13b | Novo | 52,82 s | 107,68 s | 5590 MiB |
| cpu13c | Novo | 34,35 s | 89,87 s | 5608 MiB |
| cpu13d | Novo | 20,40 s | 92,61 s | 5595 MiB |
| cpu13e | Original | 21,13 s | 93,95 s | 5923 MiB |
| cpu13f | Original | 20,55 s | 90,72 s | 5697 MiB |
| cpu13g | Novo | 21,00 s | 92,94 s | 5576 MiB |

O roteiro selecionou a versão nova tanto em C quanto em D. Conferi os hashes e rodei E e F com a original e G com a nova. Na série completa, a mediana de RAM residente passou de 5697 para 5593 MiB e a espera mediana passou de 21,13 para 27,68 s. As quatro últimas rodadas com o cache aquecido levaram entre 20,40 e 21,13 s. Nesse grupo, o tempo de CPU médio ficou em 92,34 s na original e 92,78 s na nova. A economia de trabalho na indexação não demonstrou uma redução de CPU no conjunto.

Somente A e B continuaram até a partida, com cópias do mesmo save, 125 segundos a partir da luz ambiente, DLSS em Qualidade e geração desligada. Os picos de RAM residente foram de 9721 e 9468 MiB. A mediana de desenhos por quadro mudou de 6629 para 1914 nas janelas após o aquecimento. Essa diferença de cena impede atribuir as variações de FPS, CPU e pico de RAM na partida ao código. Os intervalos acima de 150 ms persistiram nas duas sessões. Ambas registraram os mesmos 30 shaders sem tradução e avisos de leitura de buffers da GPU.

O módulo de pipelines passou nos 19 testes executados, incluindo gravação de registros maiores que o buffer e recuperação de arquivo incompleto. Três testes offline ficaram ignorados. O executável instalado usa a base isolada da versão anterior com as alterações em [created.rs](../crates/larp-gpu/src/pipeline/created.rs) e [make.rs](../crates/larp-gpu/src/pipeline/make.rs). A cópia anterior está em `target/launcher-backups/before-cpu13-0fffd7ef`.

## 13/12/2026 · testes com DLSS em Qualidade e geração desligada

A RX 5700 XT usou o perfil DLSS em Qualidade via HelixSR, com 1280×720 internos e saída 1920×1080. As sessões usaram o executável instalado `0FFFD7EF1399`, cópias do mesmo save e um cache de teste separado. O lote de 32, a luz de dia, as sombras de contato, o reflexo em 0,65 e o brilho em 1 foram preservados. O comando de teste usou entrada roteirizada para passar o menu. O enquadramento e o tempo até o personagem sair do cômodo inicial variaram.

As três primeiras medições usam as janelas de aproximadamente cinco segundos que terminaram entre 21 e 95 segundos após o primeiro registro de preenchimento ambiente. A média divide a soma de quadros pela duração total. As colunas de percentis mostram a mediana dos percentis de cada janela, em milissegundos. Uma pausa isolada pode ultrapassar esses valores.

| Rodada | Threads de renderização | Streaming | Desenhos por quadro | Janelas | FPS médio | FPS mediano | P95 | P99 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `quality13a` | 5 | 2500 MB | 4800–5400 | 5 | 17,12 | 16,57 | 70,2 | 74,3 |
| `quality13b` | 8 | 2500 MB | 4800–5400 | 4 | 16,06 | 16,02 | 73,6 | 130,0 |
| `quality13a` | 5 | 2500 MB | 2000–2600 | 2 | 19,37 | 19,37 | 59,7 | 74,8 |
| `quality13b` | 8 | 2500 MB | 2000–2600 | 9 | 20,46 | 20,77 | 54,6 | 139,5 |
| `quality13c` | 5 | 2000 MB | 2000–2600 | 8 | 17,48 | 17,54 | 82,7 | 164,8 |

Na carga maior, a rodada A teve medianas de 90% de uso global da CPU, 41,31 ms de trabalho na fila gráfica e 9,59 ms de espera por comandos ainda não enviados. Entre as nove janelas A e B dessa faixa, a passagem de preenchimento ambiente apareceu na lista das etapas mais custosas em cinco delas, com mediana de 0,38 ms nessas cinco. Essa medida cobre o efeito adicional. As filas podem se sobrepor. Na B, a mudança para oito threads também desativou a fila de computação assíncrona. O resultado mede o conjunto dessas mudanças.

A rodada C teve só 290 MB de RAM disponível na mediana das janelas leves e não chegou à faixa maior no intervalo comum. A menor disponibilidade de memória e as diferenças de cena limitam a comparação. O teste não justifica reduzir o limite de streaming. As leituras de páginas do Windows também incluem arquivos mapeados, de modo que o contador sozinho não comprova uso do arquivo de paginação.

Na rodada `quality13d`, o DirectStorage alternou entre quatro e duas threads de leitura a cada duas janelas. Oito pares entre 21 e 178 segundos cumpriram os critérios de separação de 9 a 12 segundos e diferença de até 5% no número de desenhos. O pareamento priorizou a menor diferença de desenhos, sem repetir janelas. As cenas eram leves, com cerca de 2100 desenhos por quadro na mediana.

| Leituras simultâneas | FPS médio | P95 mediano | P99 mediano | Maior intervalo |
|---|---:|---:|---:|---:|
| 4 | 19,33 | 58,0 ms | 131,2 ms | 360,2 ms |
| 2 | 19,78 | 58,5 ms | 134,5 ms | 250,5 ms |

Duas threads tiveram o menor pico isolado. A diferença no FPS e nos percentis não demonstrou melhora consistente. Manter quatro evita reduzir a capacidade de carregamento com base em uma única sessão de baixa carga.

### Validação sem medição detalhada da GPU

Na sessão `quality13e`, mantive cinco threads de renderização, quatro de leitura e 2500 MB de streaming. Desativei `LARP_CARD_TIMES` apenas nos testes finais para medir o perfil de uso normal. O launcher já executa sem esse diagnóstico. Entre 21 e 146 segundos, a média foi de **16,54 FPS reais** em 24 janelas. Nove janelas abaixo de 3000 desenhos tiveram média de 18,60 FPS. As outras quinze, entre 4000 e 5500, ficaram em 15,32 FPS, com P95 mediano de 86,0 ms e P99 mediano de 163,9 ms.

Houve intervalos acima de 150 ms em 21 das 24 janelas. O maior foi de 367,1 ms. O Windows tinha cerca de 408 MB de memória disponível na mediana, e a CPU chegou a 89% de uso mediano na faixa com mais desenhos. Os dados mostram pressão de memória e de processamento, mas não isolam a causa de cada pausa. Os logs também registraram leituras de cópias desatualizadas de buffers pertencentes à GPU nas cinco rodadas. Não foi possível relacionar esse aviso às pausas.

O perfil foi mantido. Nenhuma variação mostrou ganho consistente de fluidez. Os testes foram encerrados pelo script após a duração planejada. As 33 verificações de integridade dos arquivos originais de save, armazenamento e preferências passaram. As medições avaliam a cena de abertura desse save, sem percurso longo na rua.

## 13/12/2026 · reflexos e brilho local

O perfil de dia usa a profundidade e a direção estimada da superfície para procurar luzes visíveis no piso e nas bancadas. Cada raio consulta até 12 posições. A leitura vem de uma cópia de 64×36 amostras HDR anterior ao preenchimento, com queda suave nas bordas da tela. A aproximação pode atingir outros materiais inclinados e perde fontes fora do enquadramento. Ela não recompõe a imagem de espelhos. Os reflexos da água continuam a cargo do jogo.

No campo Extra, `LARP_AMBIENT_REFLECTION=0` desliga só esse reflexo. O valor padrão é 0,65. É preciso ter sombras de contato e profundidade compatível. O reflexo também se desliga com `LARP_SSR=1`. O SSR opaco experimental produziu madeira com aparência molhada mesmo com o filtro de pontos claros no NIS HDR. Por isso foi mantido desligado.

O bloom triangular de 5×5 usa duas etapas de cinco leituras em memória compartilhada. O flare horizontal curto cresce suavemente entre 0,36 e 0,94 na grade de realces. `LARP_AMBIENT_GLOW=0` desliga os dois efeitos adicionais. O pós-processamento original continua ativo.

No ensaio D3D12 de 80×80 na RX 5700 XT, a soma do vermelho em 28 pontos do piso passou de 2,15997 para 2,18982 com o reflexo. Sem a fonte, não houve diferença. Com uma fonte de intensidade 8, a contribuição do flare na posição (64, 25) passou de zero para 0,00049. O ponto de controle (73, 25) e o alfa permaneceram iguais. Em 1120×624, o tempo mediano da passagem de iluminação passou de 0,597 para 0,654 ms no ensaio sintético. Essa medida cobre o conjunto de mudanças da passagem.

### Medições no jogo

As duas rodadas usaram a RX 5700 XT, cópias do mesmo save, imagem interna de 1120×624 e saída de 1920×1080. A mediana usa 13 janelas de aproximadamente cinco segundos do log em cada rodada, com término entre 16 e 86 segundos após a primeira aplicação da luz ambiente. O FPS é o de base, sem contar os quadros gerados.

| Rodada | Lote máximo | FPS mediano | Tempo mediano por quadro | Desenhos por quadro, mediana |
|---|---:|---:|---:|---:|
| `floorb32` | 32 | 15,3 | 65,4 ms | 5.920 |
| `floorb64` | 64 | 15,5 | 64,6 ms | 5.586 |

Os enquadramentos e a carga de geometria variaram. A diferença de 0,2 FPS não demonstra vantagem para o lote maior. O launcher conserva o lote de 32. As duas rodadas registraram sombras de contato, reflexo em 0,65 e brilho em 1 no perfil de dia. No quadro 4377 da segunda rodada, o piso conserva a cor de madeira e a caixa continua translúcida. A porta envidraçada permanece muito clara e ainda há pontos brilhantes.

## 12/12/2026 · preenchimento experimental para outros interiores

Na rodada `20261212-155028-178-run-Comparar-GPU-LOD0.5-Balanced`, o jogo usou a luz adaptativa de base. O perfil de dia estava habilitado, mas não apareceu a mensagem de primeira correspondência com a curva de exposição da casa inicial. O usuário relatou o escurecimento em todos os interiores visitados.

A versão isolada `507CBDC514C1` acrescenta uma segunda forma de reconhecer áreas escuras. Para experimentar no PowerShell, na raiz do repositório, use o [script de teste](../teste-cpu-i3.ps1).

```powershell
.\teste-cpu-i3.ps1 -Modo Base -Diagnostico GPU -Lod 0.5 -Qualidade Balanced -Iluminacao Interiores
```

Comparar a sala da captura de 8min43s com a câmera na mesma direção e observar a passagem da porta para a rua. O modo `Base` mantém o agrupamento experimental desligado. Sem `-Iluminacao`, o script herda os ajustes do launcher. Os perfis de teste mantêm as alterações e o progresso do jogo na cópia de cada rodada.

Se uma sala continuar escura, repetir com `-Iluminacao Mapa`. A cor verde indica o peso que o reforço teria em cada superfície. Uma sala sem verde pode estar fora dos critérios, sem profundidade válida ou já sob a correção da casa. A linha `ambient rooms: GPU metering enabled` confirma que a medição foi enviada à placa, mas só o mapa mostra a influência por pixel. O shader não força uma leitura de volta para a CPU.

### Como funciona

O perfil define `LARP_AMBIENT_DAYLIGHT=1` e `LARP_AMBIENT_ROOMS=1` apenas no processo de teste. A [passagem de luz](../crates/larp-gpu/src/ambient.rs) usa a grade de amostras existente para estimar a fração de materiais próximos e escuros e a cobertura por superfícies próximas no terço superior. Céu e aberturas contam no total. A intensidade cresce suavemente entre 40% e 72% de superfícies escuras e entre 38% e 76% de cobertura superior. As distâncias são estimadas pela profundidade invertida da imagem.

Em áreas elegíveis, a grade de luz de 8×4 modula o piso de preenchimento entre 0,12 e 0,22 em unidades da cena. O peso cai a zero nos pixels distantes e iluminados. A contribuição também desaparece quando o teto desce de 0 para −2,5 EV e a correção específica de dia assume o controle. O novo caminho mantém a exposição existente e exige uma textura de profundidade compatível. Sem ela, continua o preenchimento anterior.

Essa estimativa depende do enquadramento. Pode falhar em salões grandes ou com muita vista para a rua, e uma parede próxima em um beco escuro pode acionar o reforço. A validação em interiores reais ainda está pendente.

### Validação local

No ensaio sintético D3D12 de 80×80 na RX 5700 XT, o canal vermelho da parede escura passou de 0,00565 para 0,03616 em luz linear. Uma janela de valor 50 permaneceu em 50. A rua aberta, a superfície distante, o caso de profundidade inválida, a cena já iluminada e o alfa mantiveram os valores de controle. A marca verde apareceu no cômodo e ficou ausente na rua aberta.

A comparação do caso sintético da casa deu pixels idênticos aos do shader anterior com e sem os efeitos de contato. Uma asserção antiga que esperava um halo maior ao ativar simultaneamente contato e brilho falhou em ambas as versões naquele pixel. Mantendo o contato fixo e variando só o brilho, a contribuição aumentou. A suíte de `larp-gpu` passou em 151 testes, com 14 ignorados.

Em 1120×624, após a compilação, medi as duas passagens com marcas da GPU em 18 rodadas alternadas de 32 repetições por variante, restaurando a entrada antes de cada repetição. O acréscimo mediano em relação ao shader anterior foi de 0,106 ms no cômodo e 0,068 ms na rua aberta. Esses valores são do ensaio sintético e não estimam o FPS do jogo.

## Ajuste de 13/12 para a transição da porta

Na versão 1.0.8 beta 2, o launcher ativa os dois perfis com a opção de iluminação interior. O limite de exposição continua em −8 EV. O piso máximo de luz indireta caiu de 0,92 para 0,44. O preenchimento para outros ambientes usa de 0,05 a 0,13 na escala da cena. A contribuição passa a cair também em função da luz já presente e da refletância do material.

A sombra de contato age apenas na luz rebatida, usa uma curva contínua e tem força padrão de 0,55. A nitidez do NIS em HDR acompanha a transição do perfil. No extremo, o ajuste de 0,60 equivale a 0,27. O valor salvo pelo usuário permanece igual.

Na Intel UHD 630, o ensaio D3D12 com o perfil da casa mediu 0,05399 no plano e 0,03409 no contato. O obstáculo deslocado reduziu a amostra para 0,04941. Uma rampa de 41 amplitudes de entrada manteve a ordem dos valores de saída. O teste com a RX 5700 XT no corredor da casa registrou mediana de 14 FPS na barra de título entre 16h45min20s e 16h45min49s durante as capturas, em 1120×624 internos. O perfil de dia atingiu −8 EV no banheiro mesmo sem uma janela visível.

A revisão seguinte mede a célula mais iluminada das três primeiras linhas da grade. Abaixo de 0,12 o ganho máximo é 2,35 sobre o preenchimento difuso, com transição suave até ganho unitário em 0,64. Na RX 5700 XT o ensaio D3D12 passou de 0,05454 a 0,12817 no plano sem fonte. Com abertura visível, as leituras dos dois shaders coincidiram no plano e no contato. As imagens e os tempos de 11/12 abaixo são históricos.

## Vidro e manchas em blocos

No teste com a cena base preta, a tampa do aquário e os vidros continuaram visíveis. A compressão inicial do HDR ocorre depois de medir as fontes de luz. Uma segunda curva suave limita os picos acima de 1,15 na saída HDR do NIS, depois das transparências. Essa etapa exige nitidez ativa no caminho DLSS/HelixSR. O ganho é igual nos três canais e preserva o alfa.

Desligar a leitura dos cones eliminou as listras na comparação com a câmera voltada para a cozinha. Uma média horizontal removeu as listras finas mas manteve blocos claros no piso e na camisa. Com a profundidade disponível e as sombras de contato ativas, a contribuição dos cones cai a zero quando o peso local chega a 0,5.

### Comparação do terrário

Em `depth/frame-4222.png`, a frente do terrário mostra a cobra e os galhos. A lateral tem média de 200 em 255 na região x=1121..1180, y=334..387. Em `depth/frame-4242.png`, a média lateral chega a 216 em outro ângulo. Na varanda com a porta aberta (`depth/frame-4335.png`), chega a 230. A captura do usuário com a porta fechada mostra o terrário escuro. A diferença também envolve outra camada de vidro, ângulo e adaptação da câmera. A posição do personagem sozinha não determina a intensidade.

Na área central de 1440×840, a fração de pixels com média RGB acima de 241 caiu de 0,93% em `contact/frame-4652.png` para zero em `depth/frame-4242.png`. A contagem de blocos de 12×12 com forte periodicidade horizontal de três pixels caiu de 110 para 5. Os enquadramentos diferem e texturas normais também podem acionar essa métrica. A câmera ainda pode apresentar um pico de exposição na passagem pela porta.

## Sombras de contato e brilho das fontes

Na captura de diagnóstico `cap-diag1/frame-3540-ops.txt`, a aplicação da luz e o cálculo de luz indireta leem a mesma textura de profundidade de formato 19 na resolução interna. A nova passagem lê o plano de profundidade dessa textura quando as dimensões conferem. A profundidade é invertida, como indica o contexto de reconstrução do jogo. O shader compara quatro pares de direções em três raios (4, 15 e 37 pixels a 720p). Os lados opostos de uma superfície plana se compensam mesmo em uma rampa. A rejeição de grandes diferenças de profundidade limita os contornos escuros em objetos distantes.

O bloom usa uma grade HDR de 64×36 com quatro amostras por célula, suavização de 5×5 células e um traço horizontal reservado às fontes mais intensas. A leitura termina antes de escrever na cena. O efeito depende do brilho presente na etapa de iluminação. Não afeta a interface ou fontes desenhadas só depois dessa etapa. A oclusão depende do que aparece na tela e não projeta sombras longas de objetos fora de vista.

O shader percorre a profundidade em três direções próximas à luz, com 11 amostras por direção e alcance de aproximadamente 10% da altura da imagem. A antiga 12ª amostra tinha peso zero. Ele suaviza a sombra nas pontas e rejeita superfícies muito distantes do raio. Só a luz rebatida recebe essa sombra direcional. O exterior conserva a sombra solar do jogo.

No ensaio D3D12 de 80×80 com uma abertura luminosa e um degrau de profundidade de 0,100 para 0,107, a contribuição de vermelho no contato caiu de 0,12805 para 0,01921 com as sombras ativas. Com as sombras desligadas, ambos os pontos mediram 0,18298. Com a mesma geometria, o brilho junto à abertura passou de 0,21423 para 0,30615. Um obstáculo deslocado na direção da luz reduziu a amostra de 0,12805 para 0,10620. A compressão dos realces reduziu o centro da fonte de 50 para 3,672 e preservou o alfa em 0,625. Para comparar, usar `LARP_AMBIENT_CONTACT=0;LARP_AMBIENT_GLOW=0` em Extra, preservando `LARP_AMBIENT_DAYLIGHT=1`.

No teste de tempo com os mesmos shaders e os efeitos alternadamente ligados e desligados, a mediana de 16 pares de lotes de 32 repetições em 1280×720 passou de 0,146 para 0,356 ms. As duas medições incluem a grade 8×4 e usam o piso de 0,92. A diferença de 0,210 ms inclui o brilho, as normais, as sombras direcionais e de contato na cena sintética. O ensaio não inclui o NIS. O jogo também depende da carga de geometria, do escalonamento da CPU e do tempo de apresentação.

## Luz local e relevo das superfícies

O perfil de dia agora separa a tela em 8×4 regiões. As amostras já coletadas para a iluminação indireta alimentam essa grade. A contribuição de cada ponto é limitada, inclusive quando ele representa uma abertura sem material no G-buffer. A grade é suavizada e interpolada antes de modular a luz de cada material. No interior, o shader estima a orientação da superfície pelas menores diferenças de profundidade entre vizinhos. Os cones de oclusão do jogo voltam gradualmente na saída ou quando faltam sombras de contato. A força acompanha a transição da exposição. `LARP_AMBIENT_LOCAL=0` conserva a correção de exposição com o preenchimento uniforme da seção seguinte.

A grade usa distância na tela. Uma fonte fora da tela deixa de contribuir e duas superfícies separadas por uma parede podem compartilhar a mesma região. A direção horizontal usa o centro ponderado das fontes mais fortes nas três primeiras linhas da grade. A elevação é aproximada. O algoritmo não calcula a posição tridimensional da janela nem traça raios.

Na versão anterior, um teste D3D12 na RX 5700 XT com uma abertura clara no quarto esquerdo de uma textura de 80×80 mediu 0,23486 de luz no material próximo e 0,12451 no distante. Com o preenchimento uniforme, os dois tinham 0,13855. A orientação oposta recebeu 0,15161 perto da abertura. A amostra direta permaneceu em 50 e o alfa em 0,625. Em 1280×720, a mediana de 16 pares de lotes alternados com 32 repetições passou de 0,199 para 0,227 ms no total das duas passagens. A suíte de GPU passou com 139 testes e 12 ignorados. O ensaio isolado não mede a taxa de quadros do jogo.

## Validação no jogo em 11/12 · sala e cozinha

Na casa inicial de dia, o preenchimento adaptativo sozinho ainda deixou uma camada azul na sala. Na comparação com a câmera voltada para o corredor, baixar o teto de 3 para 0 EV clareou o piso sem recuperar a porta. O piso de luz indireta era corrigido em função do teto, enquanto a exposição efetiva ainda estava abaixo dele. Separei os dois ajustes durante o teste. Reduzir apenas o brilho na apresentação final também afetaria a rua e chegaria tarde demais para recuperar os detalhes já perdidos.

O perfil opcional `LARP_AMBIENT_DAYLIGHT=1` combina o teto de −8 EV com preenchimento mínimo de 0,92 **em unidades da cena** e potência de oclusão de 1,75 no ponto de maior correção. O teto reduz a luz excessiva antes do mapeamento de tons. O preenchimento mantém visíveis os materiais nas sombras. A transição preserva o piso habitual de 0,01875 até cerca de −2,38 EV, depois dobra o preenchimento por EV reduzido. Não há outra passagem de renderização.

| Mesma câmera, capturas em 1920×1080 | Antes, quadro 6583 | Com ajuste, quadro 6707 |
|---|---:|---:|
| Pixels com média RGB ≥ 245 de 255 | 3,13% | 0,54% |
| RGB médio do sofá | 62, 93, 160 | 62, 63, 65 |
| RGB médio do piso | 94, 111, 171 | 120, 93, 78 |
| RGB médio da porta | 246, 248, 251 | 199, 212, 222 |

As capturas vieram do próprio renderizador com uma cópia do save, HelixSR em 1280×720 e geração FSR 2×. As médias usam retângulos de canto inicial inclusivo e canto final exclusivo. Sofá (1580,575)–(1810,725), piso (938,505)–(1024,685), porta (1074,128)–(1128,332). A contagem de pixels quase brancos inclui a interface. Alguns brilhos e partículas persistem. A captura periódica e a variação da câmera impedem concluir ganho de FPS.

O reconhecimento usa os dois limites e dois coeficientes da curva de exposição que o jogo envia a `PS_CalculateExposure`. A correção perde força conforme esses parâmetros se afastam dos observados. A mesma curva pode ocorrer em outros locais. Não há garantia de separação de dia e noite. Num teste com 88 amostras de constantes gravadas durante a sessão, o perfil baixou o teto para menos de zero em 75 e preservou as 11 com limite original acima de 4,5. Ajustes explícitos de teto, piso, potência de oclusão ou intensidade desativam esse perfil. Para voltar ao preenchimento adaptativo sozinho, remover `LARP_AMBIENT_DAYLIGHT=1` do campo Extra do launcher e reiniciar o jogo.

O executável local foi compilado sobre a base `16bdc88e` para preservar as demais correções do launcher instalado. As alterações de iluminação estão em [ambient.rs](../crates/larp-gpu/src/ambient.rs) e [exposure.rs](../crates/larp-gpu/src/exposure.rs) na árvore de trabalho. Os testes de `larp-gpu` nessa árvore terminaram com 138 aprovados, 12 ignorados e nenhuma falha.

## Atualização de 11/12 · correção da luz indireta

O shader agora limita a influência das superfícies muito claras com uma média logarítmica calculada nos mesmos pontos da tela. A média aritmética continua valendo até o dobro da estimativa logarítmica. Acima disso, a contribuição se aproxima suavemente de três vezes essa estimativa. A mudança dispensa outra passagem e mantém o tratamento da luz direta. O piso padrão passou de 0,10 para 0,15. O ajuste também alcança sombras externas.

Teste D3D12 com os dois shaders na RX 5700 XT, em uma textura sintética de 80×80, 100 amostras, material RGB 140/255, exposição máxima de 3 EV e luminâncias de 0,02 e 50. Com 3% das amostras claras, o preenchimento medido passou de 0,21750 para 0,02030. Com 0% e 1% de amostras claras, o novo preenchimento ficou em 0,01875. O pixel diretamente iluminado manteve o valor 50 e o canal alfa permaneceu em 0,625. Os testes também cobriram céu, valores não finitos, superfície uniforme e piso desativado.

Em 1280×720, o teste de tempo por marcações D3D12 comparou os shaders originais de `16bdc88e` com os ajustados. Foram 16 pares em ordem alternada e 32 repetições por lote sobre a mesma textura sintética. As medianas do custo das duas passagens juntas ficaram em 0,198 ms antes e 0,200 ms depois. Esse teste isolado não estima FPS em jogo. A suíte de `larp-gpu` passou em 136 testes, com 12 ignorados.

No campo Extra do launcher, `LARP_AMBIENT_FLOOR=0.1` restaura apenas o piso anterior. Para comparar com o cálculo antigo, usar `LARP_AMBIENT_ADAPTIVE=0` sem um piso explícito. Remover a variável e reiniciar o jogo para voltar ao novo padrão.

## Diagnóstico anterior à correção

Revisão de 11/12/2026 em `lumegx-rdna1`, base `e03a059e`, i3-10105 (4 núcleos, 8 threads) e RX 5700 XT de 8 GB. A análise usa os registros existentes na máquina. As mudanças propostas ainda precisam de comparação no mesmo cenário.

**Primeiro teste de desempenho** — fixar a saída em 1920×1080, a resolução do monitor ligado à Radeon. O launcher e o último `play-out.log` indicam 3840×2160. Isso quadruplica os pixels de saída. O registro em 4K termina ainda na preparação de pipelines. Os registros de jogo em 1080p também mostram 15–20 FPS, então há outros limites.

**Primeiro teste visual** — manter a compensação de exposição em zero e comparar o piso de luz de 0,10 com 0,15 no mesmo cômodo. Na implementação atual, olhar para uma área clara pode mudar a iluminação indireta do cômodo inteiro. Esse é o primeiro comportamento que eu mudaria no shader.

## Como a luz chega aos interiores

Sem consultas de raios na RDNA 1, falta parte da luz rebatida. Após `CS_ApplyCombinedDeferred`, [ambient.rs](../crates/larp-gpu/src/ambient.rs#L1082) acrescenta luz às sombras usando a cor do material e a oclusão ambiente do jogo. No registro `abv3-v3`, as texturas de cor, material e oclusão foram encontradas em 1280×720. O limite de exposição passou de 5,98 para 3 EV e o preenchimento entrou com os parâmetros padrão.

### 1. Uma janela pode mudar a luz da parede oposta

[AVERAGE](../crates/larp-gpu/src/ambient.rs#L1123) coleta uma amostra a cada oito pixels em cada eixo. Descarta materiais quase pretos e luminâncias fora de faixa. Uma superfície muito iluminada com material válido ainda entra inteira na média. [SOURCE](../crates/larp-gpu/src/ambient.rs#L1093) usa um único resultado para toda a imagem e amplifica essa média em até cinco vezes em ambientes de materiais claros.

Com os valores padrão, o preenchimento antes da oclusão é o maior entre `0,10 / 2^3 = 0,0125` e `0,10 × luminância média / (1 − refletância média limitada a 0,8)`. Exemplo sintético com refletância média de 0,30 e exposição fixa, em unidades lineares.

| Fração das amostras com luminância 50 | Restante com luminância 0,02 | Preenchimento | Luz adicionada em sombra total |
|---:|---:|---:|---:|
| 0% | 100% | 0,0125 | 1,00× |
| 0,1% | 99,9% | 0,0125 | 1,00× |
| 1% | 99% | 0,0743 | 5,94× |

O multiplicador descreve só a contribuição adicional sobre o mesmo material em sombra, antes da curva de tons. A exposição real varia. A captura histórica `cap-play68/frame-8192.png` mostra uma cozinha com bancada muito clara e rosto em contraluz. Ela antecede a correção da névoa e o piso atual, portanto serve apenas para escolher uma cena de teste.

**Mudança proposta.** No próprio grupo de redução de `AVERAGE`, comparar a média atual com uma média que limite suavemente valores extremos em relação à luminância típica da cena. Um protótipo pode usar um histograma logarítmico pequeno em memória compartilhada e limitar a cauda superior da distribuição. Manter a luz direta e o piso intactos. Medir o custo com o mesmo enquadramento antes de adicionar histórico temporal ou outra passagem em tela cheia. Se ainda houver oscilação, testar suavização com reinicialização em cortes, mudança de resolução e troca de cena.

### 2. Um canto escuro pode continuar preto mesmo com piso de luz

O piso atua antes da multiplicação pela cor ao quadrado e pela oclusão. Com abertura de 0,5, a potência padrão 2 deixa passar 25% do preenchimento. Usar 1,5 deixa passar 35,4%. Subir apenas `LARP_AMBIENT_FILL` pode não ter efeito quando a média da cena fica abaixo do piso. Em zero, ele desativa toda a passagem, inclusive o piso.

| Sintoma | Teste isolado no campo Extra do launcher | O que conferir |
|---|---|---|
| Quarto escuro ou azulado | `LARP_AMBIENT_FLOOR_SWEEP=1` | A cada 4 s o piso percorre 0, 0,05, 0,10, 0,20 e 0,40. Testar depois `LARP_AMBIENT_FLOOR=0.15` se o ideal ficar entre 0,10 e 0,20. |
| Rosto ou canto ainda muito escuro | `LARP_AMBIENT_AO=1.5` | Conferir o contato dos móveis com o chão e os detalhes do rosto. Voltar a 2 se perder contraste. |
| Clarão quando a janela entra no quadro | `LARP_AMBIENT_FILL_SWEEP=1` | Observar a mesma parede. Se o clarão persistir na etapa zero, investigar luz direta, exposição e névoa separadamente. |
| Reflexo do céu no piso ou nos olhos | `LARP_RT_MISS_INTERIOR=show` | O verde mostra a máscara experimental de reflexos. Verificar cobertura em paredes e rostos. A luz difusa funciona sem essa máscara. |

Remover a variável após cada teste e reiniciar o jogo. Preservar os demais valores do campo Extra. Conferir também a rua à noite, pois o piso e a oclusão têm alcance global. Manter os padrões para [névoa local e reflexos opacos](../crates/larp-gpu/src/pipeline/make.rs#L2075). O cache local exclui `95a773fcf109943d` após falhas de GPU. O registro `real-run-4` o associa à pré-passagem de stencil do espelho. Preservar essa proteção.

### 3. Robustez do código

- **Exposição.** [draw.rs](../crates/larp-gpu/src/draw.rs#L3983) examina a mesma entrada em várias tabelas. [exposure.rs](../crates/larp-gpu/src/exposure.rs#L171) verifica a plausibilidade dos limites apenas quando a correção está desligada. Com a correção ativa, outro bloco de constantes finitas e de tamanho suficiente pode alterar o limite global ou receber uma escrita indevida. Validar a identidade da tabela antes da escrita e testar com uma segunda tabela de tamanho igual. É um risco de código ainda sem reprodução em jogo.
- **Texturas.** [seen](../crates/larp-gpu/src/ambient.rs#L575) identifica recursos por etapa, acesso e formato. Antes de criar as views 2D do preenchimento, conferir dimensão, uma camada, uma amostra e correspondência de tamanho. O caminho de [reflexos](../crates/larp-gpu/src/ambient.rs#L871) já rejeita volumes e arrays. Registrar quando a oclusão cai para zero por textura ausente ou incompatível.
- **Diagnóstico.** Em [ambient.rs](../crates/larp-gpu/src/ambient.rs#L758), o primeiro aviso depende de `PASSES == 1`. Reflexos e máscara incrementam o mesmo contador. Usar um aviso independente para o primeiro preenchimento e contadores de passagens executadas e ignoradas. Uma linha ausente hoje é inconclusiva.

## Onde se perde tempo de quadro

Medianas dos relatórios periódicos em `target/rx-scratch`, a partir de 15 s após a primeira linha de execução do preenchimento. Os relatórios de apresentação têm cadência independente. O P90 abaixo é o percentil 90 dos tempos **médios de cada intervalo**, pelo posto mais próximo.

| Registro em 1080p | Intervalos de FPS base | Desenhos por quadro | FPS base | ms por quadro | P90 em ms | FPS exibidos com geração 2× |
|---|---:|---:|---:|---:|---:|---:|
| `abv3-v3.log`, FSR Quality | 149 | 4.678 | 15,8 | 63,4 | 81,0 | 30,4 |
| `real-run-4/play.log`, DLSS Quality | 13 | 7.297 | 10,9 | 91,9 | 101,0 | 21,4 |

O primeiro registro é do teste de compilação `x86-64-v3` com 2.500 MB de streaming. O segundo usou a configuração do jogador com 3.000 MB. Ambos registram 1280×720 internos, oito threads de gravação e geração FSR 2×. As medianas de quadros exibidos usam 153 e 14 intervalos, respectivamente. A carga de geometria difere muito entre as cenas. Não dá para atribuir a diferença ao upscaler ou à compilação.

No primeiro registro, excluindo dois intervalos com menos de mil desenhos, a mediana fica em 15,7 FPS. A menor folga de VRAM observada foi 343 MB no primeiro registro e 288 MB no segundo. Para atingir 20 FPS base a partir de 63,4 ms, seria preciso economizar 13,4 ms por quadro. Para 30 FPS, cerca de 30,1 ms.

**Cenas pesadas.** Em `fase2.log`, build de diagnóstico `53eb67c8`, 119 intervalos com pelo menos 7.000 desenhos por quadro e sem perda de marcas indicaram 91,2 ms por quadro, 70,6 ms na fila gráfica e 21,7 ms entre listas. Desses intervalos entre listas, 17,8 ms correspondiam a envios ainda não realizados. Investigar a produção de comandos na CPU e as dependências de envio. Esses tempos sozinhos não identificam a thread responsável.

| Onde medir | Mediana por quadro | Prioridade |
|---|---:|---|
| Lotes de geometria emulada, incluindo limitação, compute e desenho | 20,19 ms | Reduzir trabalho repetido em [defer_mesh e flush_mesh](../crates/larp-gpu/src/draw.rs#L5790). |
| Sombras paraboloides e em cascata, fases 21 e 23–26 | 11,20 ms | Medir separadamente ao variar sombras locais e direcionais. A configuração salva já usa qualidade baixa. |
| Fase de iluminação | 9,65 ms | Inspecionar [luzes locais](../crates/larp-gpu/src/indirect.rs#L813) `6697dff15287e544` (3,58 ms) e ativação de raios de sondas `39f0e9aeb156a61c` (1,23 ms). Preservar as saídas consumidas pelas etapas seguintes. |

Os custos por tipo de comando e por fase se sobrepõem. Somá-los contaria o mesmo trabalho duas vezes. O preenchimento adicional ficou fora dos [40 maiores custos](../crates/larp-gpu/src/cardzones.rs#L912) em todas as 119 amostras. O 40º custo teve mediana de 0,366 ms. Isso indica baixa prioridade para cortar o preenchimento, sem fornecer seu custo exato.

**Primeira otimização na CPU.** Em `r2.log`, 92 intervalos com pelo menos 3.000 itens adiados tiveram mediana de 4.915 itens, 9.829 cópias de `Vec<Had>` e 4,4 MB copiados por quadro. [bind_mesh_records](../crates/larp-gpu/src/draw.rs#L5699) acumulou 80,4 ms nas threads de gravação. Esse total inclui trabalho em paralelo. Medir a preparação de descritores, reaproveitar a capacidade dos vetores por lote e armazenar constantes em memória contígua, preservando o estado de cada comando até sua execução. Comparar com o caminho atual antes de trocar o padrão. Aumentar o lote tem alcance limitado, pois cerca de 227 dos 349 encerramentos por quadro ocorreram pela chegada de outro comando.

## O que aproveitar do Larp-Fall

O checkout `E:\Larp-Fall` em `859b18d` descreve em README e CHANGELOG um limite adaptativo, rejeição de céu e controle de névoa. O arquivo `ambient_rdna1.rs` citado está ausente. O pacote portátil em `E:\Larp-Fall-v3.0.0-PreRDNA2-CppCore` confirma no log as etapas Radiance, Reflect, Resolve e Air. Naquela execução ele solicitou 1664×936, estava com geração desligada e registrou indisponibilidade do FSR. O resultado anunciado com geração 2× não é diretamente comparável.

Vale experimentar o tratamento de luminâncias extremas. O projeto atual já usa a oclusão do jogo. Acrescentar outra oclusão pode escurecer as quinas. As variáveis `LARP_RDNA1_AMBIENT_*` e `LARP_MESH_CORNER` não são lidas neste checkout. O limite `LARP_KEPT_MIPS_MB` existe, porém aplicar 384 MB sem observar pressão de memória pode reduzir a retenção de texturas.

## Ordem do próximo teste

1. Registrar a versão usada. O repositório indica 1.0.6. O launcher instalado em `target/release` tem o mesmo SHA-256 do launcher da árvore local 1.0.7. Já os executáveis `larp.exe` das duas pastas diferem. A escolha `record_threads=5` consta no INI atual, mas o último log disponível mostra oito threads. Conferir o valor efetivo em cada execução.
2. Fixar Series S, 1080p, o mesmo save, horário e trajeto. Comparar primeiro com geração de quadros desligada. Manter o limite de 30 FPS, LOD 0,5, tráfego e pedestres em 50%, quatro workers de armazenamento e lote de 32. Alterar uma variável por vez.
3. Comparar Quality e Balanced mantendo o mesmo upscaler. Para testar FSR 3.1 do pacote padrão, guardar e retirar apenas a sobreposição `LARP_FSR_PATH` do campo Extra. Ela prevalece sobre a pasta escolhida em [play.rs](../apps/larp-launcher/src/play.rs#L483). Confirmar no log o runtime e a resolução interna. Comparar orçamento de 3.000 e 2.500 MB apenas se houver pressão de VRAM, observando recarga de texturas.
4. Fazer três passagens com cache quente, incluindo uma sala sem janela, uma porta ensolarada, o banheiro e a rua. Usar `LARP_CARD_TIMES=1` em uma rodada de diagnóstico separada. Repetir sem instrumentação para comparar FPS base e o percentil 95 dos intervalos entre apresentações. Reativar a geração 2× ao final e observar a regularidade da apresentação.

Validação desta revisão com `cargo test --locked --offline -p larp-gpu --lib` — 135 testes passaram, 12 foram ignorados e nenhum falhou. A suíte inclui compilação de shaders, limites de exposição e máscara. Não houve nova execução do jogo nem alteração das configurações.
