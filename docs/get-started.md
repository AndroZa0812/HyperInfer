# Get Started

## HyperCode (CLI)

One-line install — Linux and macOS (detects OS/arch, verifies SHA-256,
installs to `~/.hypercode/bin`):

```bash
curl -fsSL https://raw.githubusercontent.com/AndroZa0812/HyperInfer/main/scripts/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/AndroZa0812/HyperInfer/main/scripts/install.ps1 | iex
```

Or with cargo (prebuilt binaries, no compile):

```bash
cargo install cargo-binstall
cargo binstall hypercode
```

Prebuilt binaries for Linux (x86_64/aarch64), macOS (x86_64/aarch64),
and Windows (x86_64) — including the embedded WebUI — are attached to
every [GitHub release](https://github.com/AndroZa0812/HyperInfer/releases)
with `SHA256SUMS`. Keep it current with `hypercode update`.

## Rust

```bash
cargo add hyperinfer-client
```

```rust
use hyperinfer_client::HyperInferClient;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let client = HyperInferClient::new("redis://localhost:6379", "my-team").await?;
    let response = client.chat("gpt-4o-mini", "Hello!").await?;
    println!("{}", response.choices[0].message.content);
    Ok(())
}
```

## Python

```bash
pip install hyperinfer
```

```python
import asyncio
from hyperinfer import Client

async def main():
    async with Client(api_keys={"openai": "sk-..."}) as client:
        response = await client.chat(
            model="gpt-4o-mini",
            messages=[{"role": "user", "content": "Hello!"}],
        )
        print(response["choices"][0]["message"]["content"])

asyncio.run(main())
```

## Docker

```bash
docker compose up -d
# Server running at http://localhost:8080
# Dashboard at http://localhost:8080/dashboard
```
