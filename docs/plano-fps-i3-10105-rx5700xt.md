# Plano de desempenho para o i3-10105 e a RX 5700 XT

> Desde a 1.0.11, os modos `CompararEnvio`, `CompararAntiLag` e `CompararObjetos` do script não existem mais, porque as variáveis que eles usavam saíram do programa. Os resultados abaixo ficam como registro.

11/12/2026 · Base de análise `lumegx-rdna1` em `e03a059e` · Series S · 1080p

**Primeira meta proposta — 20 FPS base sustentados no percurso de rua.** Na medição de referência com 4.721 desenhos por quadro, o tempo mediano foi de 63,9 ms. Para chegar a 50 ms, precisamos recuperar 13,9 ms. A primeira entrega será uma comparação reproduzível que indique quanto desse tempo pode ser reduzido na CPU sem perder detalhes visuais.

| Meta de FPS base | Tempo máximo por quadro | Redução a partir de 63,9 ms |
|---|---:|---:|
| 20 | 50,0 ms | 13,9 ms |
| 25 | 40,0 ms | 23,9 ms |
| 30 | 33,3 ms | 30,6 ms |

Usar 25 e 30 FPS como metas posteriores. Os números são orçamentos de tempo. O ganho de cada alteração ainda precisa ser medido.

## Resultado de 13/12/2026 e próxima decisão

### CompararPipeline às 01h00 e correção das medições

**Manter o adiamento experimental.** Dos 77 relatórios da rodada `A35F5E21E5F3`, 23 passaram pelo filtro de carga e 15 eram estáveis. As dez combinações no mesmo ciclo, resolução e intervalo de tempo ultrapassaram a diferença máxima de 5% nos desenhos. A mais próxima foi de 4.131 para 4.343 (+5,13%). Houve 6.147.142 configurações antecipadas evitadas e nenhum registro sem argumentos de clamp nas janelas estáveis. Falta medir o efeito no tempo de quadro com carga comparável.

O [medidor](../crates/larp-gpu/src/host.rs) usava a última amostra de aproximadamente um segundo para FPS, tempo médio, desenhos e descartes. A GPU e os percentis cobriam cerca de cinco segundos. Os resultados anteriores abaixo usam essa amostra curta, inclusive para selecionar os pares. Os horários dos relatórios e a contagem de intervalos entre apresentações permitem estimar a mediana de 19,84 FPS nas mesmas 23 janelas, com 10 atingindo 20 FPS. Os logs antigos não permitem recuperar a carga média de desenhos de cada janela.

A partir da correção, a legenda continua atualizando a cada segundo. O log identifica a janela por `fps window`, com duração e quadros. O relatório acumula as amostras ponderadas pelos quadros e divide os custos de textura pela contagem completa. O analisador usa a duração antes de arredondar para verificar a meta de 50 ms.

Em `Entrega`, o [contador de CPU](../crates/larp-gpu/src/threadpol/usage.rs) mede o tempo de execução das threads identificadas nos dois extremos da janela. A primeira leitura estabelece a referência. A coluna de maior thread ajuda a localizar trabalho concentrado. O total do processo inclui as funções listadas e outras threads. As somas podem superar o tempo de quadro por causa do paralelismo. Uma fila gráfica abaixo de 50 ms, por si só, não identifica qual thread ou espera limita a entrega.

Repetir o comando da etapa 5B com câmera fixa numa rua carregada. Procurar pelo menos cinco pares, verificar descartes e P99 e comparar o tempo de CPU de gravação e envio com o tempo de quadro. A iluminação de interiores e os demais parâmetros ficam fixos.

### CompararObjetos às 00h43

**Manter o limite original de objetos pequenos.** O jogo confirmou a alternância de 1 para 2. O quadro melhorou em 6 dos 12 pares, com mediana de −1,35 ms e +0,55 FPS. A variação mediana de desenhos foi +7,8% e a da fila gráfica +2,39 ms. A quantidade de desenhos caiu em quatro pares. O limite maior não demonstrou uma redução consistente da carga.

Nas janelas 67 e 70, a carga passou de 4.870 para 1.574 desenhos por quadro e o tempo caiu de 52,9 para 38,7 ms. Retirando um par por vez, a mediana do efeito variou de −3,20 a +0,50 ms. O resultado principal ainda inclui os 12 pares. A cena e o próprio ajuste podem mudar a quantidade de desenhos. Na faixa de 5.500 a 6.999 desenhos da rodada completa ainda foram 16,5 FPS e 60,55 ms por quadro.

### CompararPipeline · etapa 5B

O [caminho experimental](../crates/larp-gpu/src/draw.rs) adia a configuração dos pipelines de computação e desenho durante a coleta dos registros individuais sem índices. A execução dos lotes já instala seus próprios pipelines. A escolha é fixa até o lote terminar. O estado da lista fica marcado como desconhecido durante a coleta, inclusive se a preparação falhar. Assinaturas, argumentos, retenção de recursos, diagnósticos, topologia e chamadas imediatas permanecem ativos.

```powershell
.\teste-cpu-i3.ps1 -Modo CompararPipeline -Diagnostico Entrega -Lod 0.5 -Qualidade Balanced -Iluminacao Interiores
```

Manter o jogo ativo e a câmera parada durante quatro minutos em rua movimentada. A comparação mantém Estado, reuso dos argumentos e Anti-Lag 2 ativos, sem alternar o limite de objetos nem o reuso de clamps. Em cada ciclo de seis janelas, descartar a primeira de cada bloco, as janelas sem registros e as que misturam os dois caminhos. Comparar na mesma resolução com diferença de desenhos de até 5% e separação de 10 a 21 s. A proximidade da carga vale mesmo quando o par cruza uma fronteira de faixa. O pareamento usa apenas carga e posição temporal. As faixas de P99 usam o lado Base.

O contador de configurações evitadas considera dois vínculos por item adiado nos lotes contabilizados. Conferir separadamente os registros sem argumentos e as médias arredondadas de descartes por quadro já presentes no log. Um aumento de descartes requer investigação antes de adotar a mudança. A comparação de pixels em D3D12 cobre um lote sintético e um desenho direto posterior. Ainda é preciso verificar o jogo em movimento, a estabilidade e o resultado de FPS.

### CompararClamp às 00h27

**Manter o reuso de clamps experimental.** A versão `B39844E19F1A` evitou 14.889.020 chamadas em dez janelas com reuso. Das 38 janelas acima do filtro, 24 eram estáveis. Só quatro ciclos tinham janelas estáveis dos dois lados. Os filtros de carga, resolução e proximidade deixaram dois pares.

| Janelas | Desenhos Base → Clamp | Quadro | Fila gráfica | P99 |
|---|---:|---:|---:|---:|
| 32 e 34 | 5.906 → 5.969 | +1,20 ms | +1,49 ms | +2,00 ms |
| 68 e 70 | 6.226 → 5.939 | −3,20 ms | −4,67 ms | −7,80 ms |

O par mais rápido também tinha 287 desenhos a menos. O ganho mediano de 0,35 FPS é inconclusivo. Nenhuma janela atingiu 20 FPS. Com 5.500–6.999 desenhos, 14 de 27 janelas já excederam 50 ms só na fila gráfica. Nas 20 janelas da rodada com fila gráfica em até 50 ms, o quadro ainda excedeu 50 ms. O tempo mediano de 55,95 ms precisa cair 5,95 ms para chegar a 20 FPS nessa carga.

### CompararObjetos

**Teste de visibilidade.** Reduzir o trabalho de CPU e GPU omitindo objetos pequenos mais cedo à distância pode causar aparecimento tardio de detalhes e sombras. O efeito precisa ser verificado em jogo. Medir separadamente das melhorias de código. O perfil fixa o Anti-Lag 2, Estado e reuso de argumentos ligados e deixa o reuso de clamps desligado. A configuração de iluminação permanece igual.

```powershell
.\teste-cpu-i3.ps1 -Modo CompararObjetos -Diagnostico Entrega -Lod 0.5 -Qualidade Balanced -Iluminacao Interiores
```

Manter a câmera fixa por quatro minutos em uma rua movimentada a 16–19 FPS, com placas e detalhes distantes visíveis. A cada três relatórios, o [teste](../crates/larp-hle/src/settings/cull_trial.rs) alterna o limite original com 2, ou 4 se o original já for de 2 a menos de 4. O valor passa pela mesma fila de alterações ao vivo do menu, sem gravar o arquivo. O teste respeita escolhas explícitas de `small_cull_threshold` e `draw_scale` e requer um limite original entre 0 e 4, excluindo 4.

O comparador ignora a primeira janela de cada bloco e as janelas sem confirmação do valor no jogo. Usa duas leituras consecutivas a partir de 1.500 desenhos, exige 3.500 ou mais na Base de cada par e compara as mesmas posições dos blocos do mesmo ciclo, com resolução igual e distância de 10 a 21 segundos. A redução no número de desenhos é um resultado do teste. Avaliar também quantos pares atingem 20 FPS, o P99 e o impacto visual antes de adotar qualquer ajuste.

## Histórico de 12/12/2026

### CompararAntiLag às 23h49 e teste de reuso nos clamps

**Manter Anti-Lag 2 ligado.** Em nove janelas estáveis da Base, a mediana das médias da rotina foi de 0,0025 ms e a maior média foi de 0,0030 ms por atualização. Nas 11 janelas com ele desligado, a mediana foi de 0,0002 ms. Esse custo direto é pequeno em relação às esperas observadas. A medição não isola efeitos indiretos do driver nem mede latência de entrada.

Só dois pares atenderam aos filtros. Desligar a opção reduziu o quadro em 6,70 ms no primeiro e aumentou em 4,10 ms no segundo. O P99 subiu nos dois (+1,40 e +6,90 ms). Só um par tinha o intervalo de lista pronta conferido nos dois lados. Os dados não sustentam trocar o padrão. Das 31 janelas de carga, dez tiveram fila gráfica acima de 50 ms. Entre as outras 21, o quadro passou de 50 ms em 19. O custo de geometria na fila gráfica teve mediana de 14,91 ms.

**Experimento de 13/12** — Em cada lote, a primeira operação de clamp já instala a assinatura, o pipeline e as duas referências de memória comuns. O [caminho experimental](../crates/larp-gpu/src/indirect.rs) preserva esses quatro vínculos até o fim da sequência de clamps e evita consultar o orçamento da lista sob bloqueio a cada item. As constantes, a origem, o contador e o destino continuam individuais. O teste fora da tela verifica 32 registros em D3D12, entradas desativadas, um deslocamento inválido e os endereços atribuídos em paralelo. As demais etapas do desenho continuam iguais.

```powershell
.\teste-cpu-i3.ps1 -Modo CompararClamp -Diagnostico Entrega -Lod 0.5 -Qualidade Balanced -Iluminacao Interiores
```

Manter a câmera parada por quatro minutos em uma rua a 16–19 FPS. A Base e o modo Clamp mantêm Estado, reuso de argumentos e Anti-Lag 2 ligados. A cada três relatórios a opção alterna. O comparador descarta o primeiro relatório de cada bloco e examina as duas combinações de posições possíveis dentro de cada ciclo. Exige resolução e faixa iguais, até 5% de diferença nos desenhos e separação de 10 a 21 s. Seleciona o maior número de pares sem repetir janelas e desempata pela menor soma das diferenças relativas de desenhos. Conferir o tempo por quadro e o P99 antes de adotar a opção. O tempo de clamp na GPU já faz parte da fila gráfica.

### Estado com diagnóstico de entrega às 22h50

A versão `372D791E7578` registrou 310 janelas filtradas. Das 231 com menos de 3.500 desenhos, 227 atingiram 20 FPS. Das 79 restantes, apenas 21 atingiram a meta. A mediana geral de 24 FPS reflete a maior presença de cenas leves. Em 3.500–5.499 desenhos, a mediana foi de 18,9 FPS e 52,9 ms. Com 5.500–6.999, caiu para 16,3 FPS e 61,35 ms. Houve só duas janelas acima de 7.000.

Em 55 janelas com quadro acima de 50 ms e fila gráfica até 50 ms, 54 tinham o total independente de envio pendente. A média dessas 54 foi de 6,34 ms por quadro. Entre o fechamento da última lista e a chamada de envio pelo jogo decorreram 5,37 ms da lacuna (84,8%). Apenas 0,08 ms ficaram sem atribuição. Mesmo retirando as cinco janelas com intervalo pendente de 50 ms ou mais, a primeira parcela permaneceu em 4,93 ms. A lista pode ficar aguardando outro trabalho do jogo. Adiantar o envio sem respeitar dependências pode afetar a renderização.

**Teste de Anti-Lag 2** — O log confirma que a opção estava ativa. O driver pode regular o início da atualização antes da leitura do controle. A atualização e o envio podem pertencer a quadros diferentes. O teste mede se desligar a opção muda o tempo por quadro e o intervalo de lista pronta, sem assumir uma relação causal entre os dois.

```powershell
.\teste-cpu-i3.ps1 -Modo CompararAntiLag -Diagnostico Entrega -Lod 0.5 -Qualidade Balanced -Iluminacao Interiores
```

Manter o jogo ativo por quatro minutos após o carregamento, com câmera fixa em um trecho movimentado de rua, de preferência a 16–19 FPS. Não abrir menus durante o teste. A Base usa Anti-Lag 2 ligado. SemAntiLag desliga a opção. Cada bloco dura três janelas de FPS, cerca de 15 s. Os dois lados mantêm o reuso de argumentos, a omissão de estados repetidos e as prioridades originais. O primeiro intervalo de cada bloco e as janelas sem confirmação do driver são descartados. O comparador exige pelo menos 3.500 desenhos por quadro em duas janelas consecutivas, mesma faixa e resolução, diferença de desenhos até 5% e separação de 10 a 21 s entre os membros do par.

Avaliar os pares pelo tempo por quadro, P95, P99, fila gráfica e lacuna de lista pronta. O tempo dentro da rotina de Anti-Lag inclui esperas e pode se sobrepor a outras threads. Desligar a opção pode aumentar a latência de entrada, que o teste não mede. Se não houver ganho consistente, manter a opção do usuário e investigar as esperas entre as threads do jogo.

### Estado com diagnóstico de entrega às 22h16

O filtro manteve 12 de 91 janelas. Em 76, a carga ficou abaixo de 1.500 desenhos por quadro. Outras três iniciaram uma sequência sem janela anterior válida. A mediana foi de 18 FPS e 55,55 ms por quadro com 39,98 ms de fila gráfica. Só três janelas atingiram 20 FPS. Esta rodada usou um perfil fixo e não mede ganho contra a Base.

Em oito janelas com quadro acima de 50 ms e fila gráfica em até 50 ms, a média de envio pendente foi 6,95 ms por quadro. A parcela sem atribuição ficou em 5,17 ms (74,4%). O intervalo entre lista pronta e chamada do jogo ficou em 1,43 ms. A mediana foi de 2,45 intervalos pendentes por quadro e o maior intervalo isolado durou 24,45 ms. Essas esperas podem incluir trabalho necessário.

O primeiro diagnóstico registrava o horário dos envios auxiliares sem associá-los às etapas do lote que os gerou. A nova versão usa a calibração de cada envio e limita as etapas ao instante correspondente. O relatório confere a soma por origem contra o tempo pendente e a soma dos motivos contra a parcela sem atribuição. O log anterior não permite determinar a participação dos envios auxiliares.

**Próxima rodada** — Repetir o comando abaixo com a janela do jogo ativa e sem abrir o mapa ou pausar durante o percurso. Se o período anterior ao fechamento predominar, medir gravação e simulação. Se predominar a preparação dos envios auxiliares, separar cópias, mips e esperas. Se a maior parte continuar sem atribuição, usar o motivo registrado para localizar o trecho ainda sem medição. Preservar a iluminação aprovada e a prioridade original.

### CompararPrioridade às 20h05 e diagnóstico de entrega

**Manter a prioridade original.** A política `frame` reduziu o tempo por quadro em seis de dez pares. As medianas das diferenças foram +0,30 FPS, −1,00 ms por quadro, −4,85 ms no P95 e −2,15 ms no P99. A diferença absoluta mediana de desenhos foi 12,6%. Só três pares ficaram dentro de 5% e a fila gráfica também ficou mais rápida nos três. O efeito isolado da prioridade ainda é incerto.

A proporção de intervalos XMA acima de 10 ms subiu de 0,11% para 0,48%. A taxa subiu nos dez pares. O log mostra cinco threads de gravação com prioridade inicial normal, enquanto atualização e envio já tinham prioridade acima do mínimo solicitado. É um sinal de atraso no decodificador, sem comprovar cortes audíveis.

Na rodada inteira, 11 de 74 janelas atingiram 20 FPS. A mediana do quadro ficou em 57,15 ms, a 7,15 ms da meta. O quadro ultrapassou 50 ms em 61 das 72 janelas com fila gráfica em até 50 ms. A mediana da lacuna de envio pendente foi 11,14 ms, incluindo períodos de espera.

```powershell
.\teste-cpu-i3.ps1 -Modo Estado -Diagnostico Entrega -Lod 0.5 -Qualidade Balanced -Iluminacao Interiores
```

Após o carregamento, manter a câmera parada por dois minutos em uma rua com 17–18 FPS e circular por mais dois minutos. O teste mantém os parâmetros do lado Base da rodada de prioridade, com reuso, Estado e iluminação de interiores ligados. Não há alternância. O [comparador](../tools/comparar_fps.py) roda ao sair. Usar a seção de quadro acima de 50 ms com fila gráfica em até 50 ms para decidir o próximo passo.

O [diagnóstico](../crates/larp-gpu/src/submitgap.rs) divide a lacuna entre o término do trabalho anterior da fila gráfica e o primeiro envio da submissão seguinte. Recorta as durações da CPU ao intervalo pendente, a partir da calibração da fila. A posição do envio é estimada pelo meio da consulta. Calibrações acima de 0,5 ms, horários inconsistentes e envios sem informação suficiente ficam sem atribuição. Listas repetidas, faltantes ou de chamadas diferentes permitem medir apenas as etapas conhecidas do host.

| Parcela do envio pendente | Interpretação |
|---|---|
| Antes de fechar a última lista | Período anterior ao fechamento lógico mais tardio das listas do envio. Pode incluir simulação ou gravação. |
| Lista pronta até chamada do jogo | O jogo já fechou as listas e ainda precisa chamar a fila. |
| Chamada até início do envio | Inclui a espera da fila do jogo, retenções e a preparação para entrar no host. |
| Varredura e bloqueio do envio | Entrada em `Host::submit` até aquisição do bloqueio. |
| Preparação das listas | Planejamento, esperas, cópias e preparação anterior às texturas. |
| Texturas e buffers | Parte da preparação de texturas e buffers abertos que coincide com a lacuna. |
| Finalização até envio à GPU | Demais cópias, ordenação e esperas até o primeiro envio. |
| Sem atribuição | Origem incerta. Se dominar, capturar vínculos completos com `-Diagnostico Filas`. |

A captura usa `LARP_CARD_TIMES=1` e `LARP_SUBMIT_GAPS=1`, sem gerar os CSVs da linha do tempo. O resumo verifica a soma de cada janela contra o total original antes de usá-la. As etapas usam médias das mesmas janelas. As demais tabelas continuam usando medianas. Não somar os tempos de entrega ao tempo do quadro.

### CompararEstado às 19h45 e regularidade dos quadros

**Estado continua experimental.** Na versão `CC7FEE2E367E`, a mediana das diferenças em 13 pares foi de +0,50 FPS, −2,00 ms por quadro e −2,90 ms no P95. O quadro ficou mais rápido em 10 pares. O P99 aumentou em 8 pares, com mediana das diferenças de +13,60 ms. O quadro mais longo de cada janela aumentou 17,20 ms e o P95 da variação entre quadros consecutivos aumentou 5,80 ms na mesma comparação. Cada janela dos pares contém 68 a 96 quadros. O P99 é sensível a poucas pausas.

| Desenhos por quadro | Pares | Diferença por quadro | Diferença no P99 | Pares com P99 maior |
|---|---:|---:|---:|---:|
| 3.500–5.499 | 6 | +1,50 ms | −26,75 ms | 2 |
| 5.500–6.999 | 2 | −8,65 ms | +0,35 ms | 1 |
| 7.000 ou mais | 5 | −3,50 ms | +17,40 ms | 5 |

A quantidade de desenhos variou até 5% em apenas quatro pares. Neles, o tempo por quadro caiu 1,85 ms e o P99 caiu 6,30 ms na mediana das diferenças. O cenário e a carga variam durante o percurso. Os dados justificam conferir as pausas em câmera fixa antes de adotar Estado por padrão.

Das 68 janelas, nenhuma atingiu 20 FPS. A fila gráfica ficou em até 50 ms em 43 delas. Nos trechos de 3.500 a 5.499 desenhos, a fila excedeu 50 ms em apenas 1 de 30 janelas. Com 7.000 ou mais desenhos, excedeu em 22 de 27. A primeira faixa é a mais útil para avaliar a influência da CPU. A segunda ainda exige trabalho na GPU.

**Teste de prioridade no i3.** O [script](../teste-cpu-i3.ps1) usa a política `frame` já disponível no [executável isolado](../crates/larp-gpu/src/threadpol.rs). O modo `CompararPrioridade` alterna entre a prioridade original e o mínimo acima do normal nas threads de atualização, renderização, gravação e envio do processo. A política preserva prioridades originalmente superiores. Não reduz a prioridade do áudio nem dos trabalhadores de armazenamento. O reuso e a omissão de estado ficam fixos nos dois modos, com envio experimental e agrupamento desligados. Para usar o mesmo perfil sem alternância, há o modo `Estado`. O modo `Reusar` deixa a omissão de estado desligada.

```powershell
.\teste-cpu-i3.ps1 -Modo CompararPrioridade -Diagnostico GPU -Lod 0.5 -Qualidade Balanced -Iluminacao Interiores
```

Após o carregamento, manter a câmera por três minutos em uma rua onde o jogo fique perto de 17–18 FPS. Depois passar dois minutos em uma área mais pesada. Evitar menus durante a medição. O script alterna a cada 15 segundos em janelas completas. O [comparador](../tools/comparar_fps.py) lê a mudança efetiva indicada no log, descarta a primeira janela do bloco e usa a posição das demais antes dos filtros de carga e GPU. Perdas de sequência ou lacunas acima de oito segundos interrompem o pareamento.

Comparar tempo por quadro, P95, P99, variação entre quadros e lacuna de envio pendente. Observar também os intervalos longos do decodificador XMA e os comandos lentos de áudio. Esses contadores são indícios de atraso. Confirmar se houve cortes audíveis durante o percurso. A política só deve passar ao perfil de uso se o ganho se repetir sem comprometer a regularidade e o áudio.

### CompararEnvio às 17h40 e estado de geometria

**Manter o envio experimental desligado.** Na versão `0499DB4ECEE2`, o caminho Envio venceu em 3 de 7 pares. A mediana das diferenças foi de 0,00 FPS e 0,00 ms por quadro, com −3,50 ms no P95. A diferença de 1,016 ms na preparação foi invalidada pela divisão dos totais pelo número de quadros do último segundo. Nos pares, houve 48.227 operações de mip em Envio contra 42.807 em Base (+12,7%). Em um par, havia 9.988 operações contra 1.254 mesmo com menos de 2% de variação nos desenhos. Essa diferença de trabalho limita a comparação. Nos quatro pares com variação de desenhos de até 5%, o tempo por quadro caiu 2,20 ms na mediana. A amostra é pequena para adotar o envio experimental.

Com LOD 0,5 e Balanced, 35 das 44 janelas com pelo menos 5.500 desenhos excederam 50 ms só na fila gráfica. Nessas 44, a mediana por etapa da geometria emulada foi de 8,45 ms em compute, 7,67 ms nos desenhos e 1,66 ms nos clamps. Já em 28 das 32 janelas da rodada inteira com fila gráfica em até 50 ms, o quadro ultrapassou essa duração. Tanto o custo da geometria na placa quanto o trabalho de gravação na CPU merecem atenção.

**Próximo teste.** O perfil histórico de lotes mostrou medianas de 3.259 repetições de pipeline por quadro em cada passagem, além de 6.453 repetições de SRV na passagem de compute. O modo `CompararEstado` alterna a emissão original e a omissão de chamadas repetidas a cada três relatórios de FPS. O reuso de vetores fica ligado, com agrupamento e envio experimental desligados nos dois lados.

```powershell
.\teste-cpu-i3.ps1 -Modo CompararEstado -Diagnostico GPU -Lod 0.5 -Qualidade Balanced -Iluminacao Interiores
```

Escolher uma rua movimentada depois do carregamento. Manter a câmera fixa por três minutos e depois fazer dois minutos do percurso habitual. Verificar texturas, objetos ausentes e iluminação ao entrar em um interior. O relatório mostra os contadores de chamadas omitidas e as diferenças de tempo de geometria em pares que tenham as três etapas registradas. Conferir primeiro as linhas `Estado menos Base` e o recorte com variação de desenhos de até 5%. Um contador alto sozinho não comprova ganho de FPS.

O [caminho de gravação](../crates/larp-gpu/src/draw.rs) considera apenas o último comando efetivamente emitido na mesma passagem do lote, com a mesma assinatura raiz e os mesmos heaps. O argumento fornecido pelo comando indireto anterior é excluído. A comparação de constantes considera o valor zero escrito pelo grupo de compute. A primeira execução e mudanças de assinatura usam o caminho completo. A sequência dos comandos indiretos permanece igual. O [teste fora da tela](../crates/larp-gpu/src/draw/group/offscreen.rs) compara os pixels de 0, 1, 2 e 32 desenhos, com constantes fixas e com mudanças a cada quatro itens, seguidos de um desenho direto.

### CompararCPU às 17h10 e preparação do envio

Na versão `84013D9B8268`, o reuso ficou à frente em 7 de 10 pares. A mediana das diferenças foi de +0,60 FPS, −1,90 ms por quadro, −6,15 ms no P95 e −1,33 ms de envio pendente. A diferença absoluta de desenhos teve mediana de 6,2% e chegou a 24,6%. Nos quatro pares com variação de até 5%, três melhoraram e a mediana do tempo por quadro caiu 2,65 ms. Esse recorte exploratório ainda é pequeno. O reuso fica ligado nas duas condições do próximo teste e continua opcional no uso normal.

Das 44 janelas válidas, só uma chegou a 20 FPS. Em 29 das 30 com fila gráfica de até 50 ms, o quadro passou desse limite. Nas 19 janelas com 5.500–6.999 desenhos, a fila gráfica marcou 52,81 ms na mediana. Nessa faixa ainda será preciso reduzir também o trabalho da GPU.

**Por que testar o envio de texturas.** Na linha do tempo das 13h01, somei os intervalos de estágio por quadro com início em 156–247 s ou 274–335 s, flip registrado, pelo menos 150 listas e duas chamadas à fila. Em 2.087 quadros, o estágio `TextureSend` teve mediana de 2,38 ms por quadro e P95 de 10,50 ms. A etapa inclui o envio de buffers abertos e esperas. Os intervalos podem se sobrepor ao trabalho de outras threads e à GPU. Essa captura anterior usou resolução interna diferente e perdeu vínculos de listas, por isso só orienta a escolha do teste.

```powershell
.\teste-cpu-i3.ps1 -Modo CompararEnvio -Diagnostico GPU -Lod 0.5 -Qualidade Balanced -Iluminacao Interiores
```

Depois de aquecer, manter a câmera por dois minutos em uma rua movimentada e rodar por mais três minutos no mesmo bairro para provocar carregamento. O perfil fixa o reuso de argumentos, desliga o agrupamento e alterna o preparo das texturas a cada três janelas. A primeira janela de cada bloco sai dos pares. O comparador mostra as diferenças de tempo por quadro, P95 e envio pendente, além dos tempos de CPU por etapa.

| Etapa | Medição em ms por quadro |
|---|---|
| Mips | Manutenção da memória, busca e cópia dos níveis de textura |
| Fila | Coleta dos eventos de textura, incluindo leituras pendentes |
| Cópias | Envio das texturas e atualização dos descritores do lote |
| Slots | Atualizações pendentes e liberação de descritores antigos |
| Buffers | Objetos de buffer usados com escrita em aberto |

Para avaliar o ganho, conferir se houve operações de mip em ambas as condições, se o total diminuiu e se a melhora aparece também no tempo por quadro e no P95. A contagem de operações não indica quantos lotes chegaram ao tamanho necessário para usar o índice. Se apenas o custo local diminuir, investigar a etapa dominante antes de adotar a mudança. Repetir com `-Modo Reusar` para manter o caminho anterior de texturas.

### Rodada Base com interiores às 16h34 e teste de reuso na CPU

A versão `507CBDC514C1` com iluminação de interiores aprovada, Balanced, LOD 0,5 e geração desligada marcou **17,25 FPS e 58,00 ms por quadro** na mediana de 50 janelas. Faltam 8 ms para 20 FPS na mediana. Só 3 janelas atingiram a meta. A fila gráfica teve mediana de 42,24 ms e o envio pendente de 10,86 ms. Mesmo nas 48 janelas com a fila gráfica em até 50 ms, o quadro excedeu 50 ms em 45. Essa diferença pode incluir trabalho de CPU e esperas de sincronização. As métricas podem se sobrepor.

| Desenhos por quadro | Janelas | FPS base | Quadro (ms) | Fila gráfica (ms) |
|---|---:|---:|---:|---:|
| 3.500–5.499 | 31 | 18,10 | 55,30 | 41,50 |
| 5.500–6.999 | 13 | 14,90 | 66,90 | 46,16 |
| 7.000 ou mais | 3 | 14,40 | 69,20 | 53,64 |

**Etapa 5A, segunda experiência.** A versão isolada `84013D9B8268` reaproveita os vetores de argumentos dos lotes após a última leitura. As cópias continuam independentes por desenho. O [código da CPU](../crates/larp-gpu/src/draw/cpu.rs) guarda até 32 pares por thread, com capacidade máxima de 16 parâmetros por vetor e 64 palavras por parâmetro. Vetores maiores são liberados. Os recursos D3D12 continuam seguindo o ciclo de vida do lote. O executável anterior foi preservado em `target\cpu-i3\release\larp-507CBDC514C1.exe`.

**Medição sintética em release.** Em cinco execuções, a mediana do custo de capturar e liberar 32 pares de vetores passou de 7,779 µs para 1,725 µs por lote (−77,8%). O [teste](../crates/larp-gpu/src/draw/cpu/tests.rs) usa sete argumentos por lado, um bloco de oito palavras e capacidades estáveis. Cada execução alterna os dois caminhos em 15 rodadas de mil lotes após aquecimento. A medição exclui a submissão à GPU. No jogo, mudanças de assinatura, lotes parciais e esperas podem diminuir o benefício. O teste D3D12 verificou separadamente os pixels de 0, 1, 2 e 32 desenhos indiretos seguidos por um desenho direto.

```powershell
.\teste-cpu-i3.ps1 -Modo CompararCPU -Diagnostico GPU -Lod 0.5 -Qualidade Balanced -Iluminacao Interiores
```

Escolher uma esquina movimentada após o carregamento, com a câmera parada por três minutos. O script alterna Base e Reusar a cada três relatórios, cerca de 15 s. Iluminação, resolução e LOD ficam fixos. Agrupamento, compactação e poda das tabelas ficam desligados. O relatório automático ignora a primeira janela de cada bloco no pareamento. A contagem mede pares de vetores reutilizados e pode incluir vetores que precisaram crescer.

Usar as linhas `Reusar menos Base` e verificar se o tempo por quadro cai de forma repetida sem piorar o P95. Confirmar em movimento antes de ativar por padrão. Se o efeito for pequeno mesmo com muitos pares reutilizados, medir as esperas de envio com `-Modo Base -Diagnostico Filas`, mantendo os demais parâmetros. Para medir o reuso fixo, usar `-Modo Reusar`.

### Decisão sobre o agrupamento

**Manter o agrupamento experimental desligado por padrão.** O primeiro teste reduziu o tempo de geometria nos cinco pares disponíveis. O ganho de FPS variou entre as cenas. Nas cargas a partir de 5.500 desenhos, a fila gráfica ultrapassou 50 ms em 12 de 21 janelas. Nas cargas intermediárias, a gravação e o envio de comandos continuam sendo candidatos.

### Rodada Comparar de 12/12 às 15h50

`20261212-155028-178-run-Comparar-GPU-LOD0.5-Balanced`, versão `1D6B93E75E6A`, 1120×624 internos e 1920×1080 de saída. Das 56 janelas válidas, 20 eram de transição. Nas 19 janelas estáveis com agrupamento foram evitadas 1.210.123 chamadas gráficas à API. As 17 restantes usaram Base. Só cinco pares atenderam aos filtros de posição no ciclo, resolução e faixa de desenhos.

| Agrupar menos Base | Mediana das diferenças | Intervalo observado | Pares com melhora |
|---|---:|---:|---:|
| FPS base | +0,60 | −2,00 a +2,70 | 3/5 |
| Tempo por quadro | −1,90 ms | −13,50 a +8,60 ms | 3/5 |
| P95 | −6,40 ms | −20,10 a +26,30 ms | 3/5 |
| Fila gráfica | −0,67 ms | −2,92 a +5,68 ms | 3/5 |
| Lotes de geometria | −1,08 ms | −1,99 a −0,18 ms | 5/5 |

Os pares cobrem aproximadamente 260–368 s da execução. O ganho mediano compara cada janela com a sua parceira antes de calcular a mediana. A diferença entre as medianas separadas de 15,9 e 15,7 FPS responde a outra pergunta. Como a cena varia ao longo dos 15 s entre janelas, cinco pares ainda não isolam o efeito do agrupamento.

**Iluminação da captura aos 8min43s.** Nenhum par cobre essa cena. O perfil solicitou `LARP_AMBIENT_DAYLIGHT=1`. O log confirmou o preenchimento adaptativo básico e não registrou a primeira ativação de `daylight fill profile active` em toda a rodada. O [reconhecimento](../crates/larp-gpu/src/exposure.rs#L74) usa os limites e dois coeficientes de exposição medidos na casa inicial de dia. Outros ambientes podem coincidir. O log atual não identifica qual parâmetro ficou fora da faixa nessa sala.

### Quality e Balanced com LOD 0,5

Comparei `20261212-144900-438-run-Base-GPU-LOD0.5` e `20261212-151751-960-run-Base-GPU-LOD0.5-Balanced` com o mesmo executável `A29523A4D363`. Só o `upscaler_mode` mudou entre os INIs. O HelixSR manteve o preset M, 1920×1080 de saída e geração desligada. Os logs mostram 1280×720 em Quality e 1120×624 em Balanced, queda de 24,2% nos pixels internos. Usei os mesmos filtros do par de LOD.

| Recorte | Janelas Q / B | FPS base Q / B | Quadro Q / B (ms) | Fila gráfica Q / B (ms) | P95 Q / B (ms) |
|---|---:|---:|---:|---:|---:|
| Todas as válidas | 63 / 136 | 15,30 / 16,80 | 65,20 / 59,40 | 49,13 / 44,94 | 77,60 / 68,05 |
| Primeiras 63 válidas | 63 / 63 | 15,30 / 15,40 | 65,20 / 64,80 | 49,13 / 52,34 | 77,60 / 76,80 |
| 3.500–5.499 desenhos | 20 / 63 | 16,35 / 17,10 | 61,25 / 58,40 | 42,71 / 43,49 | 75,80 / 66,60 |
| 5.500–6.999 desenhos | 34 / 49 | 15,00 / 15,40 | 66,85 / 64,90 | 51,30 / 52,69 | 78,20 / 74,90 |

Balanced teve mais cenas leves. Das 20 janelas em que chegou a 20 FPS, 17 tinham menos de 3.500 desenhos. Os primeiros 63 relatórios em cada perfil têm medianas de 5.654 e 5.605 desenhos, mas não reproduzem a mesma sequência de cenas. A diferença geral de 1,5 FPS não mede isoladamente o ganho de reduzir a resolução.

Na faixa de 5.500–6.999 desenhos em Balanced, nenhuma das 49 janelas chegou aos 20 FPS. A fila gráfica excedeu 50 ms em 33 e os lotes de geometria consumiram 15,52 ms de mediana dentro dessa fila. Faltam 14,90 ms por quadro para a meta nessa faixa. Em toda a rodada Balanced, mesmo nas 89 janelas com fila gráfica em até 50 ms, o quadro ainda excedeu 50 ms em 69 delas. Outras filas, dependências, intervalos entre envios e a CPU também podem limitar o resultado.

### Etapa 5C em teste

Versão isolada `1D6B93E75E6A` de 12/12. A cópia `target\cpu-i3\release\larp-A29523A4D363.exe` preserva a versão das rodadas de resolução. O executável habitual e o INI do launcher continuam com os hashes anteriores.

O [agrupamento](../crates/larp-gpu/src/draw/group.rs) conserva os clamps e os despachos de computação individuais. Na fase gráfica, combina somente desenhos consecutivos do mesmo lote, com pipeline, assinatura de raiz, parâmetro e argumentos reproduzidos iguais. Os registros precisam estar no mesmo recurso, contíguos com passo de 48 bytes e com espaço para a chamada a partir do deslocamento de 20 bytes. Um item ausente, sem desenho, sem clamp ou com marca individual de diagnóstico quebra o grupo. A chamada indireta continua fornecendo o endereço de cada registro.

```powershell
.\teste-cpu-i3.ps1 -Modo Comparar -Diagnostico GPU -Lod 0.5 -Qualidade Balanced
```

Usar a mesma esquina movimentada, esperar estabilizar e manter a câmera parada por dois minutos sem abrir menus. O modo `Comparar` alterna Base e Agrupar a cada três relatórios de FPS, cerca de 15 segundos. O [comparador](../tools/comparar_fps.py) descarta a primeira janela de cada bloco na análise do agrupamento. Pareia a segunda com a segunda e a terceira com a terceira dentro do ciclo, exigindo a mesma faixa de desenhos e resolução. Janelas perdidas não deslocam os pares. As linhas iniciais de totais incluem as transições e misturam os dois modos. Usar as linhas `Base par`, `Agrupar par` e a mediana das diferenças. Sem chamadas evitadas, não há evidência de que o agrupamento atuou.

O modo `Agrupar` mantém a variante ligada. `Base`, `Tabelas`, `Lotes` e `Ambos` continuam sem agrupar. Para medir apenas o potencial, `-Modo Base -Diagnostico Lotes` informa chamadas candidatas, comprimentos, quebras e custo de comparação com execução individual. Esse tempo é somado entre threads. O modo normal sem tempos de GPU é a confirmação final.

O [teste D3D12](../crates/larp-gpu/src/draw/group/offscreen.rs) comparou os pixels com e sem agrupamento em 0, 1, 2 e 32 registros e conferiu o desenho seguinte. Os testes de sequência e limites cobrem até 1.024 registros. O ganho de FPS e a equivalência visual no jogo ainda dependem de confirmação. Observar eventuais objetos faltando, sombras, cintilação e o P95 antes de aceitar a variante.

### Duas rodadas de LOD em 12/12

O executável de teste `A29523A4D363`, a saída de 1920×1080, o HelixSR Quality a 1280×720, o preset M e o perfil Base com geração desligada coincidiram. Apenas `lod_scale` mudou entre os INIs das rodadas. Os registros de inicialização confirmam os dois valores. O filtro aceita a janela atual se ela e a anterior têm pelo menos 1.500 desenhos por quadro e marcas completas da GPU. Isso exclui transições após o menu e preserva os trechos de jogo abaixo de 3.500 desenhos.

| LOD | Janelas | Desenhos/quadro | FPS base | Quadro (ms) | P95 (ms) | Fila gráfica (ms) | Lotes de geometria (ms) | Fila acima de 50 ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 0,5 | 63 | 5.654 | 15,3 | 65,2 | 77,6 | 49,13 | 14,78 | 28/63 |
| 0,25 | 37 | 5.277 | 15,5 | 64,5 | 78,6 | 49,07 | 13,94 | 18/37 |

São medianas das janelas de cerca de cinco segundos. O P95 é a mediana dos P95 de cada janela. Os lotes já estão incluídos na fila gráfica. Nas primeiras 37 janelas válidas de cada captura, foram 15,4 e 15,5 FPS. Só a primeira teve janelas acima de 7.000 desenhos. As durações e as cargas diferem, sem repetição exata da cena. Uma única janela em cada rodada chegou a 20 FPS. O resultado não justifica baixar o LOD.

- **CPU e sincronização.** Nas 54 janelas com a fila gráfica em até 50 ms, o quadro ainda excedeu 50 ms em 52. Com LOD 0,5 e 3.500–5.499 desenhos, o quadro levou 61,25 ms e a fila gráfica 42,71 ms. A lacuna antes do envio seguinte foi de 11,18 ms nas 19 de 20 janelas com essa medição. Ela pode incluir dependências e esperas. Para localizar a causa, a captura de filas precisa relacionar gravação, fechamento e envio sem perda de eventos.
- **GPU.** Com 5.500–6.999 desenhos, a fila gráfica excedeu 50 ms em 21 de 34 janelas com LOD 0,5 e em 11 de 14 com LOD 0,25. Com LOD 0,5 nessa faixa, os lotes custaram 16,04 ms. As medianas individuais de computação e desenho foram 7,29 e 7,16 ms, contra 1,53 ms para os `clamps`. Em [flush_mesh](../crates/larp-gpu/src/draw.rs#L5917), priorizar a medição de desenhos indiretos compatíveis da etapa 5C antes de alterar os `clamps`.

Para reproduzir o recorte das duas rodadas no PowerShell, execute na raiz do repositório.

```powershell
$base = Join-Path $env:LOCALAPPDATA 'larp\cpu-i3'
$a = Join-Path $base '20261212-144900-438-run-Base-GPU-LOD0.5'
$b = Join-Path $base '20261212-145744-902-run-Base-GPU-LOD0.25'
python tools\comparar_fps.py $a $b --marcas-completas --min-desenhos 1500
```

### Como repetir o teste de resolução interna

Usar a rodada de LOD 0,5 acima como referência inicial de Quality. No mesmo save, esperar o carregamento estabilizar e repetir 90 segundos do mesmo trajeto, com a câmera na mesma direção. A opção `-Qualidade` muda somente `upscaler_mode` na cópia e remove uma eventual escala forçada no processo de teste. A ausência da opção preserva o comportamento anterior.

```powershell
.\teste-cpu-i3.ps1 -Modo Base -Diagnostico GPU -Lod 0.5 -Qualidade Balanced
```

Conferir no comparador se a resolução interna caiu e a saída continuou em 1920×1080. Comparar o mesmo trecho e a mesma faixa de desenhos. Para medir o ganho apenas da resolução, repetir em câmera fixa com `-Qualidade Quality` e Balanced.

### Captura anterior de filas

A redução do custo das cópias por si só não mostrou um ganho consistente nas rodadas Base e Ambos.

A rodada `20261212-130148-822-run-Base-Filas` usou Series S, 2.500 MB de streaming, 1280×720 internos, saída 1920×1080, LOD 0,5 e geração desligada. Considerei os relatórios de GPU sem marcas perdidas em que tanto a amostra atual como a anterior tiveram pelo menos 3.500 desenhos por quadro. O filtro exclui as primeiras leituras após carregamento ou pausa. Foram 32 relatórios de GPU cobrindo 2.281 quadros e pelo menos 451 MB de folga de VRAM nas leituras associadas.

| Desenhos por quadro | Amostras | FPS base | Quadro (ms) | Gravação na CPU (ms) | Fila gráfica (ms) | Geometria emulada (ms) | Antes do envio (ms) |
|---|---:|---:|---:|---:|---:|---:|---:|
| 3.500–5.499 | 6 | 15,65 | 63,85 | 60,80 | 46,42 | 14,65 | 13,40 |
| 5.500–6.999 | 16 | 14,30 | 69,80 | 65,25 | 56,82 | 17,46 | 10,16 |
| 7.000 ou mais | 10 | 13,50 | 74,05 | 67,70 | 58,95 | 18,30 | 9,65 |

São medianas de janelas. A fase de gravação mede do primeiro início ao último fechamento, incluindo trabalho concorrente. Os tempos de GPU usam as marcas da placa. A coluna de geometria soma `clamps`, `compute` e `draws` dos lotes emulados, já contabilizados na fila gráfica. A última coluna mede os intervalos em que a próxima submissão ainda não tinha sido enviada. Pode incluir dependências e o próprio custo do diagnóstico. Não somar as colunas.

Em 24 das 26 janelas a partir de 5.500 desenhos, a fila gráfica sozinha excedeu 50 ms. A mediana dessa fila foi de 57,89 ms, com 17,70 ms nos lotes emulados. Para 20 FPS, o custo gráfico mediano teria de cair pelo menos 7,89 ms nessa carga, mesmo que a CPU entregasse todos os comandos a tempo. Nos trechos intermediários, a fila em 46,42 ms e a lacuna de 13,40 ms mantêm a entrega pela CPU como candidata.

**Gravação e chamada do jogo.** No CSV principal, selecionei quadros com início de flip entre 156–247 s ou 274–335 s do relógio da linha do tempo, com próximo flip, pelo menos 150 listas e duas chamadas à fila. Dos 2.088 quadros, 1.714 tiveram o maior intervalo entre o fim da primeira chamada e o início da segunda. Em 1.615 quadros, a quantidade de chamadas e a identificação das listas de entrada no CSV auxiliar bateram com as chamadas do CSV principal, por quadro, thread e intervalo.

Em 1.353 desses quadros, a segunda chamada consumia uma única lista com o fechamento confirmado nos dois arquivos. Era uma chamada de computação e sua lista já estava fechada havia 18,22 ms de mediana. Esse intervalo pode incluir outras dependências do jogo. O tempo entre as duas chamadas não é uma estimativa de tempo recuperável. A análise dessa amostra parcial se restringe à CPU.

**Limite da captura.** O CSV auxiliar perdeu 825.755 eventos em 37 blocos. Os blocos atingiram o limite de 32.768 eventos, com pico de 62.413 solicitações em uma janela de uma thread. Isso impede ligar com segurança as lacunas da GPU às listas individuais. O relatório agregado do `play.log` usa contadores independentes. A nova versão de teste `A29523A4D363` ampliou o limite, manteve a detecção de perdas e passou no teste sintético com o pico observado. A confirmação em jogo continua pendente.

### Como repetir o par de LOD

Usar o mesmo save, uma esquina fixa e o mesmo trajeto por 60 a 90 segundos após o aquecimento em cada rodada. Fechar o jogo antes de iniciar a próxima. O modo `GPU` mede a placa sem gravar os dois CSVs da linha do tempo. O parâmetro `-Lod` só modifica `lod_scale` na cópia da rodada. Sem o parâmetro, o script preserva o valor original.

```powershell
.\teste-cpu-i3.ps1 -Modo Base -Diagnostico GPU -Lod 0.5 -Qualidade Quality
.\teste-cpu-i3.ps1 -Modo Base -Diagnostico GPU -Lod 0.25 -Qualidade Quality
python tools/comparar_fps.py "pasta A" "pasta B" --marcas-completas --min-desenhos 1500
```

Comparar primeiro o mesmo trecho com `--de` e `--ate`, incluindo também as amostras que caírem abaixo de 3.500 desenhos com o LOD menor. Conferir carros, prédios e vegetação distantes. Se houver menos desenhos, menor custo de geometria e menor tempo por quadro, medir um valor de qualidade aceitável e confirmar sem diagnóstico. Se o custo gráfico continuar alto, investigar os lotes em [flush_mesh](../crates/larp-gpu/src/draw.rs#L5917). Se a GPU ficar abaixo de 50 ms e o quadro continuar acima, usar `-Diagnostico Filas` com a captura corrigida para localizar a dependência.

## Primeira versão de teste para o i3-10105, RX 5700 XT e 16 GB

O [script de teste](../teste-cpu-i3.ps1) usa `target\cpu-i3\release\larp.exe` em todas as variantes. As otimizações são independentes e vêm desligadas. O executável e o INI do launcher habitual ficam intactos. O modo de verificação executa apenas `larp config`. Para recompilar essa versão na raiz do repositório, usar os comandos abaixo.

```powershell
$env:LARP_DXC_JOBS = '2'
cargo build --release --locked --offline -j 2 --target-dir target/cpu-i3 -p larp
.\teste-cpu-i3.ps1 -Verificar
```

Cada rodada usa o diretório do jogo de `target\release\launcher.ini`, as DLLs D3D12 e o HelixSR dessa instalação. A pasta de cada execução fica em `%LOCALAPPDATA%\larp\cpu-i3`. Ali ficam os logs, os INIs e o manifesto `perfil.txt` com os parâmetros e hashes. Nas execuções do jogo, o script copia também os saves e o armazenamento do título. **O progresso do teste fica nessa cópia.** O cache de shaders continua compartilhado com a instalação normal. Para voltar a jogar no perfil normal, abrir o launcher habitual.

O script fixa Series S, cinco threads de gravação do jogo, quatro workers de armazenamento, duas threads de compilação em segundo plano, lote de 32, histórico de quatro tabelas e geração desligada via `LARP_FRAME_GENERATION=off`. O perfil de origem forneceu 1080p, DLSS Quality via HelixSR, limite de 30, texturas um nível abaixo, LOD 0,5, sombras baixas, tráfego e multidões em 50%. As alterações futuras do INI também serão copiadas. Manter o mesmo INI entre rodadas.

### Roteiro curto

Fechar o jogo entre os comandos. Começar com a referência de 3.000 MB e repetir com 2.500 MB. Para as comparações de CPU, o script usa 2.500 MB por padrão. Se o orçamento maior for estável e preferível, acrescentar `-Streaming 3000` em todas as rodadas. O orçamento de streaming é uma parte da memória de vídeo usada pelo jogo.

```powershell
.\teste-cpu-i3.ps1 -Modo Base -Streaming 3000
.\teste-cpu-i3.ps1 -Modo Base
.\teste-cpu-i3.ps1 -Modo Tabelas
.\teste-cpu-i3.ps1 -Modo Lotes
.\teste-cpu-i3.ps1 -Modo Ambos
```

| Modo | `LARP_TABLE_PRUNE` | `LARP_MESH_COMPACT_ARGS` | Trabalho alterado |
|---|---|---|---|
| Base | 0 | 0 | Referência do mesmo binário |
| Tabelas | 1 | 0 | Pula a leitura de candidatos que no máximo empatariam com a anterior |
| Lotes | 0 | 1 | Mantém o índice de cada parâmetro e copia somente blocos de constantes ativos |
| Ambos | 1 | 1 | Testa a combinação após avaliar cada opção isolada |

Para o teste isolado do tamanho do histórico, usar `-Modo Base -Historico 0` ou `-Historico 1` contra o padrão 4. Com zero, a busca no histórico está desativada e a poda não tem efeito. Para conferir o esforço de cada etapa, repetir a referência e a variante escolhida com `-Diagnostico Tabelas` ou `-Diagnostico Lotes`. Procurar `table shelf per frame`, `tablefill::entries`, `source word bytes` e `bytes cloned` em `play.log`. Os contadores de origem incluem palavras que ficaram em parâmetros desconhecidos ou em views. Usar `-Diagnostico Filas` em uma execução à parte. Remover o parâmetro de diagnóstico na comparação final de FPS.

```powershell
python tools/comparar_fps.py "pasta da rodada Base" "pasta da rodada Tabelas" --de 160 --ate 220
.\teste-cpu-i3.ps1 -Modo Base -Diagnostico Filas
python tools/analisar_filas.py "pasta da rodada Filas"
```

Os tempos de exemplo representam uma rua já aquecida. Ajustar o intervalo aos instantes reais de cada percurso. O [comparador](../tools/comparar_fps.py) mostra medianas e P90 das médias das janelas, agrupa por desenhos e informa a folga mínima de VRAM observada. Uma folga negativa exige conferir os avisos de memória antes de atribuir lentidão à CPU. O [analisador de filas](../tools/analisar_filas.py) cria um CSV ordenado pelo tempo ainda sem envio em cada submissão vinculada.

### Validação local em 11/12/2026

Build experimental `DEA986807C526A1576515B93D219C24CD85EC7004E3F2EA9424896CFF2909BB5` (SHA-256). Os hashes do executável habitual e do INI do launcher permaneceram iguais. A compilação avisou que o manifesto de shaders está desatualizado e o cache usará as chaves calculadas pelas fontes. Descartar o primeiro percurso de aquecimento.

No i3-10105, executei o [microbenchmark](../crates/larp-gpu/src/draw/cpu/tests.rs) três vezes depois de encerrar a compilação. Cada execução alternou a ordem do caminho de referência e do experimental em quinze rodadas após o aquecimento. A tabela mostra a mediana das três medianas.

| Carga sintética | Base | Experimento |
|---|---:|---:|
| Quatro tabelas de 16 registros, anterior com 8 acertos, todas precisam ser avaliadas | 80 ns | 80 ns |
| Quatro tabelas de 16 registros, anterior com 16 acertos, todas descartáveis | 78 ns | 7 ns |
| Lote de 32 pares de sete argumentos, sem blocos antigos | 8,37 µs | 8,02 µs |
| Mesmo lote com dois blocos antigos de oito palavras por lado | 15,91 µs | 8,42 µs |

O cenário de tabelas usa registros sintéticos residentes em memória. O cenário de lotes inclui criação e descarte das cópias. O alocador do teste pode diferir do jogo. A linha de maior redução em tabelas depende de a anterior impedir qualquer vitória do histórico. As medidas não estabelecem a frequência dessas situações no jogo nem a redução de tempo por quadro.

```powershell
cargo test --release --locked --offline --target-dir target/cpu-i3 -j 1 -p larp-gpu --lib draw::cpu::tests::recording_costs -- --ignored --nocapture --test-threads=1
```

**Verificações feitas.** A suíte de GPU passou em debug e release. Durante uma repetição em debug, o teste de concorrência `seqlock_concurrent_land_and_upload_never_produce_false_different` falhou uma vez por não observar uma comparação igual. Passou cinco vezes isolado e na repetição completa. Os quatro testes de configurações e os cinco testes do analisador passaram. O comparador reproduziu os 15,6 FPS históricos na faixa de 3.500 a 5.499 desenhos. Os cinco testes do script usaram `-Verificar`. A rodada de 12/12 permitiu validar os agregados da fila. A validação visual e a correlação completa por lista continuam pendentes.

## Ordem de ataque

**Primeiro teste de CPU nas tabelas, sem recompilar.** Com a VRAM estável, manter `lod_scale = 0.5` e comparar `LARP_TABLE_SHELF=4` com `LARP_TABLE_SHELF=0`. O teste mede se procurar uma tabela anterior custa mais do que reconstruir as entradas. Repetir com `1` se o modo sem histórico reduzir a busca mas aumentar o trabalho de reconstrução.

**Primeira alteração de código.** Ligar cada lista fechada na CPU ao envio que realmente a levou para a GPU. Isso decide qual função otimizar primeiro. Uma redução em trabalho que termina cedo pode não mudar um único quadro.

| Ordem | Pergunta | Entrega | Sinal para avançar |
|---|---|---|---|
| 0 | A referência é estável? | Perfil repetível, cópias dos INIs e três passagens iguais | Sem pressão sustentada de VRAM e variação registrada |
| 1 | Qual lista chega tarde à GPU? | Correlação entre gravação, chamada do jogo, envio real e intervalo da fila | Atraso atribuído a uma etapa e a um conjunto de listas |
| 2 | A preparação das tabelas está nessas listas? | Comparação do histórico de tabelas e protótipo dirigido pelo custo por entrada | Fecha as listas mais cedo, com os mesmos descritores |
| 3 | O lote copia dados que nunca usa? | Cópia seletiva dos argumentos e, se necessário, buffers reutilizáveis | Menos alocações por item e melhora no quadro |
| 4 | A coleta grava estado que o lote reaplica? | Experimento restrito à configuração de pipeline no lote | Mesma sequência de desenhos, menos chamadas ao driver |
| 5 | Desenhos consecutivos podem compartilhar uma chamada? | Contagem de grupos elegíveis, seguida de teste de execução indireta em grupo | Menos chamadas, mesmos registros e custo menor na CPU ou GPU |
| 6 | A placa ainda passa de 50 ms? | Perfil de geometria e qualidade por trecho | Meta atingida ou custo restante demonstrado |

Os itens 2 a 5 são candidatos independentes. Escolher o de maior participação nas listas que atrasam o envio. A ordem da tabela é a preferência inicial em caso de empate.

## Evidências que orientam o plano

| Registro local | Recorte e resultado | Consequência |
|---|---|---|
| `abv3-v3.log` | 97 amostras com 3.500 a 5.499 desenhos por quadro deram 15,6 FPS base. Nas 24 amostras com 1.500 a 3.499, a mediana foi de 20,45 FPS. | Medir o efeito de reduzir a quantidade de desenhos no mesmo percurso. A cena muda entre as faixas históricas. |
| `play42.log` | 15 amostras com 3.500 a 5.499 desenhos, 63,1 ms por quadro, 46,1 ms na fila gráfica e 12,63 ms entre listas antes do envio seguinte. | Há margem para antecipar comandos. A lacuna inclui dependências do jogo e não identifica sozinha a thread responsável. |
| `fase2.log` | 119 amostras com 7.000 desenhos ou mais, sem perda de marcas. Medianas de 91,2 ms por quadro, 70,62 ms na fila gráfica e 20,19 ms em lotes de geometria emulada nessa fila. | Nessa carga, mesmo entregando os comandos a tempo, a GPU ainda excede o orçamento de 50 ms. |
| `play.log` do launcher de 11/12 às 19h02 | Houve dois avisos de VRAM cheia. O uso chegou a 6.827 MB para 5.996 MB disponíveis. Nas sete últimas amostras, a mediana caiu para 2,2 FPS. | Isolar pressão de memória antes de comparar CPU. |

Os arquivos históricos em `target/rx-scratch` vêm de versões, configurações e cenas diferentes. Servem para escolher hipóteses. Todas as decisões de implementação abaixo dependem de uma nova referência na mesma versão.

## Etapa 1 · Fixar a referência

- [ ] Registrar o commit, alterações locais relevantes e hashes SHA-256 de `larp.exe` e do launcher usados. Guardar cópias dos dois INIs e do perfil Extra antes dos testes. Preservar ajustes de iluminação, DirectStorage e demais alterações locais.
- [ ] Usar o mesmo executável em cada comparação. Fixar Series S, 1920×1080, DLSS Quality via HelixSR, limite 30, geração desligada, texturas um nível abaixo, sombras locais e direcionais baixas, pedestres e tráfego em 50%, lote de 32, quatro workers de armazenamento e `LARP_PIPELINE_HOLD=all`. Manter os outros valores do jogador.
- [ ] Confirmar em `play-out.log` o perfil aplicado, incluindo `lod_scale`. Confirmar em `play.log` a resolução interna, a ausência de geração ativa, os avisos de memória e o término do aquecimento dos pipelines. Não apagar caches.
- [ ] Guardar os registros de cada rodada fora do código-fonte, em uma pasta distinta. O launcher da árvore de desenvolvimento regrava `%LOCALAPPDATA%\larp\logs\play.log` e `play-out.log` no início da sessão seguinte. O arquivo da linha do tempo também é recriado.

### Percurso e controle de variação

| Trecho | Execução sugerida | O que revela |
|---|---|---|
| Interior | 45 s com câmera fixa na sala e 15 s olhando para a porta | Custo de referência, iluminação, reflexos e estabilidade da imagem |
| Rua | 60 s na mesma esquina e 60 s andando até o mesmo ponto | Produção de comandos e sombras em cena com geometria |
| Deslocamento | 120 s no mesmo trajeto de carro, repetindo duas mudanças de câmera | Streaming, pressão de VRAM e travadas |

Partir do mesmo save, horário e clima. Aquecer com uma volta descartada. Marcar os tempos de início e fim dos trechos e excluir menus, carregamento e pausas. Anotar desvios de rota e eventos inesperados. Repetir a referência sem alterações três vezes. Usar a amplitude das três medianas de tempo por trecho como estimativa inicial do ruído.

Na triagem, executar um par A/B na rua. Se o resultado for promissor ou inconclusivo, completar três pares, alternando A/B, B/A, A/B. Confirmar a opção vencedora nos outros trechos. Usar reinícios para mudanças de orçamento, resolução, upscaler e número de threads.

**Saída** — Uma linha por trecho, condição e execução, com versão, opções, FPS base, mediana e P90 das médias registradas, desenhos por quadro, menor folga de VRAM e anomalias. Para a confirmação por quadro, acrescentar P90 e P95 dos intervalos entre trocas de quadro.

## Etapa 2 · Separar memória, geometria e paralelismo

Mudar apenas a variável indicada em cada linha. A configuração estável de um teste serve de referência para o seguinte. O teste de LOD reduzido é diagnóstico. Repor o LOD original antes de comparar o código.

| Ordem | A | B | Decisão |
|---|---|---|---|
| 1. Streaming | 3.000 MB | 2.500 MB | Preferir o maior orçamento que sustente folga e regularidade. Não baixar de 2.500 MB: com 2.000 MB o jogo recusa carregamentos por muito tempo e faltam modelos e menus. Conferir texturas borradas ou recargas ao girar. |
| 2. Geometria | `lod_scale = 0.5` | `lod_scale = 0.25` | Comparar o percurso inteiro e contar quantos desenhos saíram. Examinar prédios, vegetação e carros distantes. Registrar o custo visual. |
| 3. Gravação | `LARP_SUBRENDER_WORKERS=5` | `LARP_SUBRENDER_WORKERS=8` | Comparar tempo de gravação, envio pendente, mediana e P95. Testar 6 se houver ganho de um lado e piora de regularidade do outro. |
| 4. Carga gráfica | DLSS Quality | DLSS Balanced | Manter a mesma saída, o mesmo modelo e o mesmo LOD. Ver se a fila gráfica cai e se a redução chega ao tempo total. |

**Duas particularidades desta árvore**

- O [controle de distância](../crates/larp-hle/src/settings.rs#L1022) preserva valores explícitos. O perfil já escolhe `lod_scale = 0.5`. Para o teste 2, usar `-Lod 0.25` na cópia isolada do script. O controle geral de distância ainda pode alterar a grama e o descarte de objetos pequenos. O [catálogo de valores](../crates/larp-game/src/settings.rs#L617) classifica a opção como experimental.
- O [launcher desta branch](../apps/larp-launcher/src/play.rs#L479) repassa Extra. O binário instalado na análise veio de outra árvore com a opção `record_threads`. Usar uma única definição explícita em Extra para cada teste. Em [subrender.rs](../apps/larp/src/subrender.rs#L624), cinco preserva o caminho original e oito ativa a expansão com computação assíncrona desligada. Verificar a mensagem de expansão em oito. O modo original pode ficar silencioso. Comparar os modos completos.

**Decisão ao fim da etapa** — Se a fila gráfica sozinha superar 50 ms no trecho, abrir também a etapa 6. Se houver folga na fila gráfica e atraso recorrente antes dos envios, priorizar as etapas 3 a 5. Se a VRAM seguir excedida, estabilizar o perfil antes de estimar qualquer ganho de código.

## Etapa 3 · Localizar o atraso no quadro

Usar os diagnósticos abaixo em passagens separadas, preservando o restante do campo Extra. Retirar os diagnósticos para a comparação final de FPS.

| Passagem | Variáveis existentes | Ler no resultado |
|---|---|---|
| A | `LARP_CARD_TIMES=1` | Tempo das filas gráfica e compute, lacunas antes e depois do envio, custo de clamps, compute e desenhos. Excluir da análise da fila os intervalos com marcas perdidas. |
| B | `LARP_FRAME_TIMELINE=1` e `LARP_FRAME_TIMELINE_FILE` com caminho exclusivo | Do primeiro reset ao último fechamento, duração das listas mais longas, intervalo até a próxima troca de quadro e esperas no envio. |
| C | `LARP_DRAW_CALLS=1` e `LARP_TABLE_STEPS=1` | Quantidade e custo das tabelas reconstruídas, reaproveitadas ou com leituras pendentes. O relatório de tabelas depende do primeiro sinalizador nesta árvore. |
| D | `LARP_ENTRY_STEPS=1` | Entradas resolvidas, views já existentes, trabalho para torná-las legíveis e divergências das chaves de repetição. |
| E | `LARP_MESH_STEPS=1` | Itens por lote, motivos de fechamento, tempo em bind, cópias de argumentos, descarte e execução. |

Em [host.rs](../crates/larp-gpu/src/host.rs#L13253), a taxa é calculada aproximadamente a cada segundo e impressa aproximadamente a cada cinco. O campo comum `ms on the GPU` contabiliza espera do envio. Para a execução da placa usar [cardzones.rs](../crates/larp-gpu/src/cardzones.rs#L57). As janelas dos dois relatórios podem ter durações diferentes.

Na validação sem diagnóstico extra, usar também a linha `times between presents` de [Meter::intervals_line](../crates/larp-gpu/src/host.rs#L13208). Ela já informa mediana, P95 e P99 dos intervalos entre retornos de apresentação em cada janela. A mediana dos P95 das janelas não equivale ao P95 do percurso inteiro.

Para obter tempos individuais com [timeline.rs](../crates/larp-gpu/src/timeline.rs#L207), selecionar eventos `kind=1`, ordenar por `tag` e calcular a diferença de `t0_ns` entre tags consecutivas, dividida por um milhão. Usar apenas pares completos dentro do trecho. Esses intervalos descrevem a cadência do jogo. A cadência exibida com geração é outra medição.

**Entrega técnica** — Uma tabela por trecho com os custos da CPU por mil entradas e por mil itens de mesh, além do tempo total do quadro e da fila. Não somar tempos de threads paralelas nem funções aninhadas. Se o tempo de gravação permanecer alto com poucas chamadas, usar `LARP_SAMPLE` em uma execução separada, iniciando no trecho já aquecido, para localizar contenção, trabalho do jogo ou descompressão.

### Primeira alteração · Descobrir a lista que atrasa o envio

**Achado adicional na captura de CPU.** O arquivo `frame-timeline.csv` associado a `r2.log` contém 772 quadros completos a partir de 160 s com pelo menos 200 listas e alguma lista com 100 comandos ou mais. Para reduzir a variação de carga, separei os 236 quadros com 46.000 a 51.000 comandos registrados e oito ou nove chamadas do jogo a `ExecuteCommandLists`. São comandos de gravação, incluindo mudanças de estado. A contagem de desenhos é outra métrica.

| Medida nesse recorte | Resultado |
|---|---:|
| Tempo mediano entre duas trocas de quadro | 84,40 ms |
| Do retorno da primeira chamada ao início da segunda | 34,67 ms de mediana |
| Quadros em que esse intervalo foi o maior entre chamadas consecutivas | 197 de 236 |
| Quadros com pelo menos uma lista de 100 ou mais comandos fechada nesse intervalo | 226 de 236 |
| Do último desses fechamentos até a segunda chamada, nos 226 quadros | 0,89 ms de mediana |

A primeira hipótese é que o jogo espera as listas de gravação antes do segundo envio. Os 34,67 ms incluem trabalho concorrente. Durante parte desse período a GPU pode executar a submissão anterior. O arquivo antigo registra eventos por thread e tempo, sem associar cada lista à chamada que a consumiu. Portanto, não é possível afirmar que esses 34,67 ms sejam recuperáveis.

**Como reproduzir o recorte.** No CSV, para cada par consecutivo de trocas, juntar por `tag` os eventos de lista `kind=2` e somar `arg`. Selecionar chamadas `kind=3` com `arg=17` nessa versão, que corresponde a [Place::Queue](../crates/larp-gpu/src/submitzones.rs#L77). Ordenar por `t0_ns` e calcular `início[i+1] − fim[i]`. Para a última linha da tabela, filtrar listas com `arg >= 100` cujo fechamento esteja entre as duas chamadas e tomar o fechamento mais tardio. Repetir a análise com todos os quadros no ensaio novo. A seleção acima descreve uma carga histórica específica.

#### Mudança 1 · Acrescentar identidade aos eventos

| Onde mexer | Como implementar |
|---|---|
| [timeline.rs](../crates/larp-gpu/src/timeline.rs#L111) e [list.rs](../crates/larp-gpu/src/list.rs#L1118) | Manter o CSV atual. Em arquivo auxiliar opcional, registrar a identidade da gravação após `host.reset()`, usando [HostList::id](../crates/larp-gpu/src/host.rs#L11940). Carregar o mesmo identificador até o fechamento. Registrar também o número do quadro e a thread. |
| [list.rs · cut](../crates/larp-gpu/src/list.rs#L628) e [detach_parts](../crates/larp-gpu/src/list.rs#L817) | Quando a lista se dividir, registrar cada parte com identidade própria e ligação à gravação original. Distinguir uma lista reapresentada de outra gravação feita no mesmo objeto. |
| [queue.rs · execute](../crates/larp-gpu/src/queue.rs#L702) e [submit_cut](../crates/larp-gpu/src/queue.rs#L232) | Numerar a chamada do jogo e associar suas partes antes da transferência de propriedade. Seguir as que ficam retidas até a liberação. Preservar posição, fila e motivo da retenção. |
| [host.rs · submit](../crates/larp-gpu/src/host.rs#L9525) | Registrar os IDs de `runs` na ordem efetiva, o número interno da submissão e o instante da primeira emissão. Associar explicitamente o número de `Host::submit` ao de [Sending](../crates/larp-gpu/src/cardzones.rs#L490). Eles vêm de contadores diferentes. |
| [cardzones.rs · between](../crates/larp-gpu/src/cardzones.rs#L789) | Exportar por fila e submissão as parcelas já calculadas antes do envio e depois dele, incluindo espera de cópia, da outra fila ou de origem desconhecida. Manter a categoria das listas internas da camada. |

A [captura auxiliar](../crates/larp-gpu/src/timeline/links.rs) funciona com `LARP_FRAME_TIMELINE=1` e `LARP_CARD_TIMES=1` juntos. Ela acrescenta o sufixo `.links.csv` ao nome da linha do tempo. A partir da correção de 12/12, cada thread acumula até 131.072 eventos entre descargas, alocados sob demanda em blocos de 2.048. A linha `lost` preserva a thread e o instante da primeira perda. Seus campos `x` e `y` registram a quantidade perdida e o instante da última perda em ns. A gravação em disco ocorre por janela. O CSV original mantém seu formato. Pode faltar a janela final ao sair. O analisador rejeita capturas com registros `lost`, descarta relações ambíguas e separa ocorrências sem fechamento ou frequência.

| Evento | Chaves e dados auxiliares `x, y, z, w` |
|---|---|
| `reset`, `cut_wait`, `cut_write`, `close` | `list` identifica a gravação física. No corte, `x` é a próxima parte. No fechamento, `x, y, z` são início da gravação lógica, comandos e tempo nos hooks. |
| `execute`, `part` | `call` identifica a chamada do jogo. Na chamada, `queue` é o tipo de fila do jogo e `x` a quantidade de listas. Na parte, `x, y, z` são posição, índice da parte e motivo do encaminhamento. O valor 0 indica envio direto, 1 indica fila já retida e 2 indica o trecho processado por partes a partir da primeira espera. |
| `submit`, `run`, `skip` | `host` identifica a submissão interna. Na submissão, `x, y, z` são número de listas, envio assíncrono e trabalho próprio da camada. Em cada lista, indicam ordem, posição no vetor de emissão e se pertence ao jogo. `skip` fica fora da análise de emissão. |
| `send` | Associa `host` a `card` imediatamente antes da emissão de um grupo. `x` conta listas incluindo auxiliares. `y` identifica as esperas anteriores à primeira emissão. Fila física 0 é gráfica e 1 é compute. |
| `gap`, `inside`, `unknown` | Associam a fila física e `card` à lacuna. Em `gap`, `x, y` são ticks antes e após o envio. Em `inside`, `y` é o intervalo interno. Em `unknown`, `x` é o intervalo sem relógio de envio. `z` é a frequência em Hz e `w` é a máscara de esperas, com 1 para cópia, 2 para a outra fila e 4 para a busca do relay. |

O resumo usa o fechamento final da lista lógica, preserva intervalos negativos e distingue a primeira emissão da emissão que contém a última lista do jogo. Os tempos de preparação incluem retenções. Uma espera marcada identifica uma dependência possível. Os intervalos `inside` e `unknown` não entram na estimativa de tempo pendente. Inspecionar também marcas de GPU perdidas no log. Ainda falta validar uma captura completa sem perda de vínculos e medir o custo por operação de cada lista.

#### Mudança 2 · Medir trabalho na lista certa

Em [with_state_timed](../crates/larp-gpu/src/list.rs#L322), medir o trabalho no estado da lista. Contar por gravação os comandos, execuções indiretas e despachos nos pontos que distinguem cada tipo de comando. Somar entradas novas e reaproveitadas em `stand` e itens adiados em `defer_mesh`. Amostrar o custo por bloco apenas nas listas de interesse. Em uma segunda execução, separar tempo esperando o mutex de estado do tempo dentro dele. A métrica `extra` do CSV atual inclui o tempo dentro dos hooks, inclusive pausas da thread.

Para cada submissão com trabalho ainda não enviado, identificar a última parte necessária a terminar. Calcular as três durações abaixo usando os eventos da mesma chamada. Se a relação for ambígua, registrar como desconhecida.

```text
produção        = último fechamento necessário − primeiro início das listas necessárias
entrega do jogo = entrada em execute − último fechamento necessário
preparação      = primeira emissão efetiva − entrada em execute
```

Separar retenções e esperas explícitas dentro da preparação. Se a mesma chamada originar vários envios, registrar quando cada parte ficou pronta. A emissão inicial de uma lista auxiliar não comprova que todas as listas do jogo foram enviadas. Conservar intervalos negativos para investigar sobreposição ou vínculo incorreto.

| Resultado observado | Próxima mudança |
|---|---|
| A fila fica sem trabalho enquanto uma lista com muitas tabelas termina | Etapa 4, primeiro histórico de tabelas e depois resolução de views |
| Predominam binds de mesh, gravação indireta ou cópias | Etapa 5, começar pelo item mais caro nas listas tardias |
| As listas já estavam prontas e o jogo demorou a chamar `execute` | Amostrar as threads de atualização, renderização e envio. Comparar 5 e 8 threads, tempo efetivamente executado e tempo à espera de CPU. Procurar a dependência antes de mudar prioridades. |
| O jogo já chamou `execute` mas a emissão atrasou | Separar em [submitzones.rs](../crates/larp-gpu/src/submitzones.rs#L21) o custo de `Lock`, `Blocked`, `AskOnce`, `Steps`, `Preludes`, `Flush` e `Execute`. Medir a etapa dominante e seus recursos, preservando a ordem das dependências. |
| A submissão já chegou e aguarda a fila de cópia ou a outra fila | Identificar o produtor da dependência. Medir o que pode ser preparado antes, mantendo a sincronização. |
| A fila gráfica se mantém ocupada acima de 50 ms | Antecipar a etapa 6. Manter otimizações de CPU em avaliação apenas se reduzirem travadas ou ajudarem outras cenas. |

**Validação da medição.** Testar lista dividida, duas submissões da mesma gravação, reset, fila retida, retorno antecipado e trecho sem marca de GPU. Conferir se a soma por categoria reproduz os totais originais de `between` na mesma janela. Registrar quantos eventos ficaram sem vínculo. Comparar a execução instrumentada com a referência simples antes de tirar conclusões.

## Etapa 4 · Descritores, em três alterações independentes

A CPU executa [table_lists](../crates/larp-gpu/src/draw.rs#L6307) → [stage_lists](../crates/larp-gpu/src/draw.rs#L6354) → [stand](../crates/larp-gpu/src/draw.rs#L6706) → [list_entry_inner](../crates/larp-gpu/src/draw.rs#L7333). Atacar primeiro o nível em que o custo medido se concentra.

| Evidência histórica | Interpretação |
|---|---|
| `t2s.log`, 35 amostras com pelo menos 8.000 chamadas de `table_lists` por quadro | Dos 81,42 ms acumulados em tabelas, 67,72 ms ocorreram em `stand` e 32,16 ms em `list_entry`. As funções estão aninhadas. |
| `r2.log`, 89 amostras com pelo menos 30.000 entradas por quadro | Medianas de 39.424 entradas, 22.211 reencontros de views existentes e 20,00 ms nessa resolução. A preparação das estruturas de construção somou 8,52 ms nas classes medidas. |
| Mesma seleção de `r2.log` | A última consulta a `ready` para views reencontradas custou 0,21 ms acumulado. Otimizar só essa consulta tem alcance pequeno. |

### 4A · Reduzir a busca nas tabelas anteriores

O [histórico por slot](../crates/larp-gpu/src/draw.rs#L1299) guarda até quatro tabelas por padrão. A função `alike` compara registros de 32 bytes com os de cada candidato compatível. Mesmo quando a tabela imediatamente anterior coincide por completo, o código ainda procura o melhor candidato no histórico.

1. Comparar `LARP_TABLE_SHELF=4`, `0` e, se necessário, `1`, reiniciando a cada valor. Zero mantém a comparação com a tabela imediatamente anterior. Recolher custo de preparação, entradas resolvidas, contagem de reconstruções, tempo por mil desenhos e duração das listas tardias. Se quatro for melhor, preservar esse padrão.
2. Em [stand](../crates/larp-gpu/src/draw.rs#L6776), separar os contadores de candidatos examinados, registros comparados, bytes copiados por `Built::copy_from`, vitórias do histórico e coincidências completas. Medir também quanto tempo cabe a [tablefill::entries](../crates/larp-gpu/src/tablefill.rs#L117), hoje dentro da preparação.
3. Testar encerrar a busca quando a anterior já atingiu o máximo possível. Só pular um candidato se o número de entradas dele for menor ou igual à pontuação da anterior. Se qualquer candidato puder superar essa pontuação, seguir a seleção original. Manter a mesma regra de empate, ordem de retenção, verificações de `part`, `list`, `live`, `heap`, `layout` e `moved`.
4. Em modo de conferência, comparar a escolha da referência com a nova sobre os mesmos dados imutáveis antes de alterar o histórico. Medir custo da verificação em execução separada. Se quase nenhuma busca terminar cedo, retirar o protótipo.

```text
melhor_anterior = pontuação válida da tabela anterior, se houver
para cada candidato válido na ordem original
    se melhor_anterior existe e tamanho do candidato <= melhor_anterior
        pular a comparação dos registros desse candidato
    senão
        calcular a mesma pontuação e o mesmo desempate por posição
aplicar o vencedor somente se superar a anterior, ou se não houver anterior válida
```

**Testes** — Histórico vazio, tabela anterior inválida, empate entre candidatos, comprimentos distintos, pontuação máxima, troca de layout e movimento de slots. Para dados sintéticos gerados, exigir a mesma escolha e a mesma ordem final do histórico.

### 4B · Resolver a view existente com menos consultas

A sequência atual tenta [quick](../crates/larp-gpu/src/descriptor/stage.rs#L1118). Se o slot ainda não estiver pronto, recorre a [take](../crates/larp-gpu/src/descriptor/stage.rs#L1364). Uma view já existente pode passar pelos dois caminhos.

- Contar separadamente `quick` sem resposta, resposta com slot ainda não nomeado, slot nomeado com leitura pendente e acerto completo. Separar registros comuns, memória posicionada e mips. Se o segundo acesso for raro nas listas tardias, encerrar aqui.
- Para registros comuns, testar carregar uma única vez a referência à entrada da tabela e repassá-la a uma função interna de [take_kept](../crates/larp-gpu/src/descriptor/stage.rs#L1470). Revalidar chave e geração com a mesma ordenação atômica. Preservar `kept_answering`, `touch`, aquisição do recurso e o caminho original quando faltar a entrada. Manter os demais tipos como estão.
- Em [Seen::ready](../crates/larp-gpu/src/draw.rs#L1626), conservar a distinção entre leitura, escrita, textura e abertura de objeto. Separar o tempo de `readable` do cronômetro que o envolve em `SEEN_MADE`. Medir o custo efetivo antes de mexer nos conjuntos de bits.

**Testes** — O mesmo registro lido e depois escrito, reabertura de buffer, textura escrita entre dois acessos, troca de geração, slot removido e view nula. Conferir `word`, `owed`, `lasts` e `own`. Evitar executar duas vezes rotinas que modificam o estado do recurso. Usar entradas sintéticas independentes e comparar os efeitos finais.

### 4C · Evitar reconstrução que o perfil demonstrar cara

Se a decodificação do layout dominar, separar a sequência imutável de índices e classes dos bits mutáveis de cada lista. Testar primeiro no escopo de uma gravação que tenha vida útil e identidade de layout comprovadas. Manter os resultados por preenchimento, as seleções por constantes e as gerações de recurso fora dessa estrutura. Na falta de garantia de estabilidade, decodificar normalmente.

**Limites** — A chave K3 de `r2.log` apresentou divergência de palavra ou pendência em 12,07% das repetições dentro da lista. A chave mais restrita L6 de `t2s.log` cobriu apenas 0,21 ms acumulado. Não introduzir cache global por endereço. A comparação simples de 32 bytes em `stand` não substitui a leitura protegida em [staged_record](../crates/larp-gpu/src/descriptor.rs#L1549). A distinção está documentada em [recordshortcuts.rs](../crates/larp-gpu/src/recordshortcuts.rs#L20).

## Etapa 5 · Lotes de geometria emulada

Em `r2.log`, 92 amostras com pelo menos 3.000 itens adiados deram cerca de 4.915 itens por quadro. [bind_mesh_records](../crates/larp-gpu/src/draw.rs#L5713) acumulou 80,44 ms. As duas cópias de argumentos somaram 5,38 ms. As melhorias de tabelas podem reduzir o primeiro custo, portanto repetir o perfil ao mudar de etapa.

### 5A · Primeiro protótipo de memória, copiar apenas os dados usados

[Sent::begin](../crates/larp-gpu/src/draw.rs#L2491) invalida o tipo dos parâmetros e mantém a capacidade dos vetores. Ao trocar de constantes para uma view, `Sent::set` atualiza tipo e valor. O [clone em defer_mesh](../crates/larp-gpu/src/draw.rs#L5857) copia também `words` quando o tipo atual já não consome aquelas palavras. [replay_args](../crates/larp-gpu/src/draw.rs#L434) consulta as palavras apenas para `Arg::Constants`.

O histórico registra por quadro 68.735 elementos copiados, cerca de 22.313 com tipo desconhecido e 28.805 com vetor de palavras não vazio. Essas categorias podem se sobrepor. O contador atual de vetores não vazios não informa quantos continham constantes ativas.

1. Em [mesh_defer_stats](../crates/larp-gpu/src/draw.rs#L553), medir na origem, antes da cópia, vetores não vazios e bytes separados por tipo desconhecido, view ou tabela e constantes. Contar também os bytes efetivamente copiados no destino.
2. Criar uma função de captura específica dos itens adiados. Conservar comprimento, posição e os campos escalares de cada argumento. Copiar as palavras apenas quando o tipo for `Constants`. Manter o vetor de origem intacto. Não alterar o comportamento geral de `Clone` nem limpar `self.sent` para economizar memória.
3. Validar a sequência lógica que `replay_args` emitiria, ignorando os parâmetros de registros fornecidos pelo próprio comando indireto. Comparar a captura antes e depois de a origem sofrer outra alteração. O item adiado precisa manter os valores da hora da coleta.
4. Se as alocações permanecerem caras, substituir os vetores internos por um vetor contíguo de palavras por lote e intervalos por argumento. Usar índices estáveis mesmo após realocação. Reaproveitar a capacidade após a última leitura no `flush`. Limitar retenção em listas ociosas seguindo o princípio de [reuse_built_vec](../crates/larp-gpu/src/draw.rs#L1311).

```text
para cada parâmetro na posição original
    copiar tipo e valor
    se o tipo é Constants, copiar as palavras válidas do parâmetro
    caso contrário, guardar um vetor vazio
```

**Teste mínimo** — Na mesma posição, passar por constantes → SRV → inválido → constantes menores. Adiar um item após cada mudança e só então reproduzir todos. Comparar tipo, parâmetro, valores emitidos, número de palavras e ordem. Incluir lote vazio, lote cheio, item sem desenho e término antecipado.

### 5B · Evitar emitir estado antecipado que o lote vai substituir

Durante a coleta, [bind_timed](../crates/larp-gpu/src/draw.rs#L3602) prepara recursos e configura a lista real. Depois, [flush_mesh](../crates/larp-gpu/src/draw.rs#L5917) faz os clamps, executa os computes e desenha os itens. A mediana histórica foi de aproximadamente 9.830 chamadas a `SetPipelineState` durante a coleta, antes da reprodução do lote.

1. Medir quanto da configuração na coleta ocorre em lotes que chegam à execução. Identificar operações intermediárias que dependem do pipeline corrente. Preservar a emissão normal se houver uma operação dependente ou de efeito incerto.
2. Começar exclusivamente por `SetPipelineState` no caminho adiado de um registro sem índices. Separar o pipeline preparado do que está efetivamente na lista. Preservar `used_pipeline_by`, `list.keep`, preparação das tabelas e recursos, transições, limpeza de aliases, topologia e diagnóstico de falha.
3. Quando a emissão for omitida, o estado de pipeline real deve continuar representando o que foi gravado ou ser marcado como desconhecido. Invalidá-lo em falha de bind, retorno antecipado, mudança de heap, fechamento ou final do lote. O próximo comando comum precisa repor seu estado.
4. Manter assinaturas e parâmetros de raiz no primeiro protótipo. Só estudar a captura isolada dos argumentos se o perfil mostrar custo relevante depois dessa alteração. Nunca misturar a versão experimental e a original no mesmo lote.

**Testes** — Pipeline comum antes e depois de mesh, troca de heap, troca de assinatura, falha no segundo bind, lista dividida, falta de espaço e comando que obriga fechamento antes do limite. Verificar referências COM e mensagens de diagnóstico. Um ganho obtido por descarte adicional de comandos reprova a mudança.

### 5C · Agrupar desenhos indiretos consecutivos e compatíveis

Aumentar o limite do lote tem alcance reduzido. Aproximadamente 227 de 349 fechamentos históricos ocorreram pela chegada de outro comando. A proposta aqui é reduzir chamadas **dentro** dos lotes de 32 já existentes.

A [assinatura](../crates/larp-gpu/src/meshrecords.rs#L364) usa o passo [BATCH_RECORD_BYTES de 48 bytes](../crates/larp-gpu/src/indirect.rs#L624). O desenho começa a 20 bytes do início do registro. O [laço gráfico](../crates/larp-gpu/src/draw/group.rs#L205) chama `ExecuteIndirect` com contagem um na referência e com o comprimento da sequência compatível no experimento. Em `r2.log`, cerca de 1.654 itens por quadro tinham vetor gráfico igual ao anterior, e cerca de 3.288 repetiam o pipeline gráfico. As contagens são independentes. A interseção elegível ainda precisa ser medida.

**Primeiro, contar sem agrupar.** Para cada item com desenho, estender a sequência apenas enquanto todos os requisitos abaixo se mantiverem.

- Mesmo pipeline, assinatura de raiz, assinatura de comando, parâmetro de registros e estado gráfico relevante.
- Mesmos argumentos efetivamente reproduzidos, exceto o parâmetro que a assinatura indireta fornece. Se houver estado necessário sem comprovação, encerrar a sequência.
- Mesmo recurso de argumentos e deslocamento exatamente contíguo. [indirect_slot](../crates/larp-gpu/src/host.rs#L11791) pode trocar de buffer durante o lote. Validar o fim do intervalo com aritmética verificada e capacidade suficiente para a chamada inteira, incluindo o deslocamento do desenho.
- Nenhum item ausente, sem desenho ou com erro no clamp. Preservar a ordem e não atravessar limites de lote. Quando for necessária uma marca de diagnóstico por item, conservar a execução individual.

Registrar comprimentos, causas de quebra e o total potencial de chamadas removidas, calculado como a soma de `comprimento − 1`. Medir o custo da comparação. Se a economia potencial superar esse custo, executar a experiência somente no laço gráfico, com retorno automático à chamada individual para casos incertos.

```text
i = primeiro item
enquanto houver itens
    se o item não tem desenho válido, manter o tratamento atual e avançar
    n = maior sequência comprovadamente compatível a partir de i
    se n == 1, emitir o caminho de referência
    se n > 1, aplicar o estado comum e executar n registros a partir do primeiro desenho
    avançar n itens
```

**Teste de equivalência** — Expandir os grupos em uma sequência de tuplas de recurso, deslocamento, estado e parâmetro de registros. Exigir igualdade exata com a sequência original, inclusive na troca de buffer, buraco, último registro e limite de capacidade. Comparar o resultado em textura fora da tela em D3D12 com contagens 0, 1, 2 e 32. Conferir o comando seguinte. Manter o compute individual até haver dados próprios para ele.

## Etapa 6 · Cenas que excedem o orçamento da GPU

No recorte pesado de `fase2.log`, a fila gráfica sozinha excedeu a meta de 20 FPS em 20,62 ms na mediana. Os lotes de mesh consumiram 20,19 ms. Mesmo uma redução muito grande nesses lotes pode deixar outras fases como limite.

1. **Distinguir quantidade de trabalho e custo por item.** Com a câmera fixa, comparar LOD 0.5 e 0.25. Medir desenhos, itens de mesh e tempo de clamps, compute e desenho por quadro. Depois comparar Quality e Balanced com LOD 0.5. Usar a mesma saída e o mesmo modelo de reconstrução. Se a resolução mudar pouco a fila e o LOD mudar muito, priorizar geometria.
2. **Se a redução de LOD ajudar e causar perda visual**, restaurar 0.5 e testar somente `small_cull_threshold = 2` contra `default`. Conferir objetos pequenos, sombras e tráfego à distância. Reportar esse perfil à parte do ganho de código.
3. **Se os clamps dominarem**, medir quantos itens consecutivos de [mesh_records_batch_args](../crates/larp-gpu/src/indirect.rs#L694) compartilham os recursos de entrada e contagem. Endereço igual isolado não basta. Testar primeiro em dados sintéticos os limites de grupos, orçamento e espaço no buffer. Comparar byte a byte os registros gerados e a ordem de alocação antes de considerar um despacho agrupado.
4. **Se o restante dominar**, ordenar os programas e fases pelo tempo da fila, sem somar classificações sobrepostas. Testar um ajuste por vez na fase dominante. Em sombras, conferir se a mudança reduz desenhos nas cascatas. Em iluminação, observar tempo por resolução e validar as saídas consumidas depois. Manter o limite de grupos, personagens, veículos e proteções de estabilidade.

**Saída** — Informar por trecho o melhor resultado com a qualidade original, o melhor perfil opcional com redução visual e o custo restante até 50 ms.

## Etapa 7 · Aceite, regressão e entrega

Critérios propostos para esta máquina, a calibrar com a repetibilidade da etapa 1.

- [ ] **Desempenho.** Para aceitar uma otimização de código, procurar ganho na mesma direção em pelo menos dois dos três pares, com redução mediana superior à variação observada na referência. Verificar que o P95 não piorou além da variação normal. Se a vantagem aparecer somente no P95, classificá-la como melhora de regularidade e confirmar a mediana estável.
- [ ] **Meta de 20 FPS.** No trecho de rua, exigir mediana e P90 dos intervalos individuais de quadro em até 50 ms nas três passagens finais. Publicar também o P95, o percentual acima de 50 ms e os resultados das cenas pesadas. Repetir sem instrumentação para confirmar a taxa base.
- [ ] **Imagem e estabilidade.** Nas provas de código, manter a mesma qualidade e conferir contagem de desenhos, comandos descartados e geometria visível. Repetir sala, porta, rua, espelhos, veículos e movimento rápido. Fazer uma sessão contínua de 15 minutos para observar VRAM, áudio, recarga de texturas e falhas de dispositivo.
- [ ] **Regressão automatizada.** Adicionar testes de equivalência ao módulo alterado e rodar os comandos abaixo no checkout de teste antes de substituir qualquer executável em uso.

```powershell
cargo test --locked --offline -p larp-hle --lib settings::tests::
cargo test --locked --offline -p larp-gpu --lib
cargo build --locked --offline --release -j 2 --target-dir target/cpu-i3 -p larp
python -B tools/test_analisar_filas.py
```

- [ ] **Reversão.** Uma alteração de comportamento por vez, com comparação entre caminho atual e experimental no mesmo binário. Na primeira divergência visual, erro de dispositivo ou resultado incorreto, voltar ao caminho anterior e preservar os registros do caso. Restaurar o perfil original ao final dos ensaios. Reativar a geração 2× para medir a experiência exibida em separado.
- [ ] **Entrega.** Registrar versão, configurações, números e resultado de cada hipótese. Documentar somente opções que tenham sido implementadas. Deixar como padrão apenas alterações aprovadas nos testes de equivalência, estabilidade e desempenho.

### Ficha para registrar o resultado de cada par

| Trecho e versão | Alteração | FPS base A/B | Mediana A/B em ms | P90 e P95 A/B em ms | Desenhos A/B | Fila e envio pendente A/B em ms | Folga mínima A/B em MB | Imagem e decisão |
|---|---|---|---|---|---|---|---|---|
| Rua · par 1 | Streaming 3.000 / 2.500 MB | — | — | — | — | — | — | Pendente |

**Teste de memória previsto originalmente** — Preservar o perfil, aquecer o cache com geração desligada, repetir a rua com 3.000 MB e iniciar a comparação com 2.500 MB. Se os avisos de memória cheia reaparecerem, classificar essas passagens como testes de memória e obter a referência de CPU no orçamento estável.
