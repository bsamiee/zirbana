# [MODELS]

GPU machines and the `gpus` a process asks for, how a container reaches its GPUs on a machine and in a cluster, and model serving as instances on GPU machines.

## [01]-[GPUS]

GPUs are capacity of a machine, and a process asks for them by count:
- GPU machines are a GPU size of their vendor, `<vendor>.server({ size, region })` like any machine, each size's GPU count and model data of its vendor module
- `gpus` of a process is a whole count above zero, and placement keeps machines whose free GPUs hold it
- GPUs are never shared between things: each placed thing reserves its count of its machine's GPUs, recorded with its placement
- Owned machines read their GPU count and model by `nvidia-smi --query-gpu=name,memory.total --format=csv` at the `Read` before their first placement
- Sizes holding GPUs of more than one model are absent from every vendor table, so a count names one model per machine

GPU machines add NVIDIA's own stack to their baseline:
- NVIDIA's driver from the distribution's packages, and NVIDIA's container toolkit from NVIDIA's package repository
- `nvidia-ctk cdi generate` writes the machine's CDI specification at each baseline converge, so a driver upgrade rewrites it
- Docker Engine reads CDI specifications by default since Docker 28, and handles NVIDIA requests through CDI
- K3s finds NVIDIA's runtime on its `PATH`, adds it to its containerd configuration, and writes the `nvidia` RuntimeClass

Each process's GPUs reach its container:
- Under `'machine'` each container takes a device request of driver `cdi` for its reserved devices, `nvidia.com/gpu=<index>` each
- Reserved indexes differ per thing, so things on one machine never share a GPU
- Under `'cluster'` each pod takes an `nvidia.com/gpu` limit and `runtimeClassName: nvidia`, and NVIDIA's device plugin on each GPU node advertises its GPUs
- Processes stating `gpus` in an environment with no GPU machine are refused at planning as `Unhonored`, naming the process, its count, and each machine's GPUs
- `local` holds no NVIDIA GPU on a Mac, so a process stating `gpus` runs under `exec` as a native program, reaching Metal through its own framework (MLX, MPS)
- Mac guests reach Apple's GPU through libkrun's Venus as Vulkan alone, and NVIDIA ships no CUDA for macOS, so no Mac runs an NVIDIA container
- Containers and serving instances of `local` stating `gpus` on a Mac run on the backend's first GPU machine whose free GPUs hold the count
- Each runs there as a sandbox of the session, its ports forwarded to this computer's loopback over SSH, and is removed at the session's end
- Backends holding no GPU machine refuse such a container at planning by name, since no NVIDIA GPU exists for it to run on

## [02]-[SERVING]

Model serving is a category of stated instances, each serving one open-weight model on its environment's GPU machines:
- `instance(models, '<name>', { model })` states one, `model` the model's Hugging Face repository (`<owner>/<model>`), and no request derives one
- Members are vLLM, the default, and SGLang, each its catalog image at its pin, chosen by `members`
- Apps reach a serving instance by passing its value in their `inference([...])` request, beside vendor modules' models, and read it through the inference gateway alone
- Each instance answers OpenAI's API, its server's own form, so it shares a fallback list with OpenAI-shaped providers
- Vendors' own models hold no self-hosted form, so they take their vendor's module, as payment events take theirs

What the engine derives for each instance:
- Members run `vllm serve <model>` with `--served-model-name` of the instance's name, or SGLang's `--model-path` with that name
- GPU count is the fewest GPUs of one machine whose memory at vLLM's default utilization, 0.9, holds the weights and one full sequence's KV cache
- Weights' size and the cache's per-token size come from the model's safetensors index and `config.json`, read at planning's `Read`, never at resolution
- Servers refuse to start where their cache holds no sequence of the model's length, so weights alone undercount, and no row states a count
- `place(instance, { on })` names its machines, and `replicas` spreads copies over them as every instance's standbys follow the spread order
- Weights download once per machine into a project of its store filesystem, kept across releases, and a gated model reads `HF_TOKEN` from the secret store
- Readiness is `{ http: '/health' }` with `within` derived from the weights' size, which `plan` prints
- Each instance checks by `--api-key` a key the engine generates, held by the inference gateway alone
- No unsigned call reaches an instance over the tailnet
- Under `'cluster'` an instance is a StatefulSet of its replicas, its weights a `local` PersistentVolume per node
- Instances no GPU machine of their environment holds are refused at planning as `Unhonored`, naming the instance, its count, and each machine's GPUs
