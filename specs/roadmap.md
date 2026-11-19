# Roadmap

Ordered milestones. Each ends with a proof. A milestone is planned work, not
an available capability.

1. **Live loop.** `myce new`, dev host, standalone 2D window, Nybl hosting,
   the [world model](world.md), hot reload, and the MCP capabilities.
   *Proof:* from the empty template, an agent builds Pong and then Breakout
   using only MCP and file edits, without restarting the game.
2. **Ship.** Bundle, export without `editor`, native executable and browser
   build.
   *Proof:* Pong and Breakout run from an exported build on a machine with no
   toolchain, and from static hosting in a browser.
3. **Multiplayer.** Server and client roles, replication, several processes
   under the dev host, server export.
   *Proof:* two-player Pong between a native client and a browser client on
   an exported server, with the agent hot reloading all three during
   development.
4. **Browser authoring.** A browser client joins the control channel.
5. **3D.** World and rendering on `sgl-3d`.

Audio follows milestone 1: SGL gains it, then the engine exposes it
([D-23](decisions.md)).

Unplaced: client-hosted internal server, AOT-compiled scripts in release
builds.
