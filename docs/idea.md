# Idea

I am thinking to build an Open source some kindof system. Currently there are few challenges people are facing:

- They see new thing on github but cant use or see it
  - Things:
    - Inference frameworks
    - Diffusion models
    - Music apps
    - General things
    - Blah, Blah, Blah
    - Text editors
    - GUI, CLI, applications
  - There are no ways to have a good window manager
    - That lets you manage claude sessions, codex and whatever
    - No good speech to text models which can have a generalised view to see things
    - Also manage other devices
  - There is nothing for general public to help and manage this whole system

Speech to text: https://huggingface.co/TelegramMessenger/TinyASR

Hence we need to find a solution for this. This would be like a thing over your operating system always on
on your own subs or we will sell them inference.

For example. I have a slack message from my manager about something that needs to work on. Now i have to go check, think about things, pull repos, start managing everything, etc
Maybe something like always on agent automatically picks it up, sends to some agent, starts working, fixes, pushes and opens a pr, does something. like think this way. also at the same time not causing issues
with my work or interrupting it. like i came from run my agent noticied it automatically with something, and did all things like maybe a twt post, health check logs, refrigerator checks, reminders and more.
Think like this whole cycle. People have a lot of issues and custom workflows in life and they cannot build everything on their own. there needs to be a new system on top of their things to help them manage
this. you get my point

Few things to get started with working on

- A windown manager kindof directly controlling via OS api
- A notification primitive
- speech to text working
- defining of one always on agent and a some form of os agent how knows what to call and so it can control the system
- logging, tracing in a compactful way
- protocol definition so we can define one protocol so in future adding an window manager would be fine aswell
- Interrating with a terminal, being able to use it, having its knowledge and surface info and cheap less token use
- Context and token clear usage and agents info, cost and more, status and stuff
- Like full os detection, new agent use fast, knowledge grep and store somehow and so
