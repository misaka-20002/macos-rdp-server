---
name: decision-review
description: 找出“没问过用户就替用户做的决定”，包括漏做的部分。改了代码、规则或配置之后，向用户汇报之前使用；改了说明文档也要用；只改测试时不用。
---

审查员是独立的小模型，看不到你的解释。它会误报，也会漏报，所以由你复核，由用户决定。

1. **生成材料**（会话编号在会话开头的提示里）：
   `python3 .claude/skills/decision-review/decision_review.py prepare --session <编号>`
   没有编号时用 `--base <你动手前的提交> --request "<用户的原话，不要转述>"`。显示“没有改动”就结束。
2. **审查**：它每打印一个文件，就开一个 haiku 子代理（可以同时开），原样使用这段提示，不加任何解释或辩护：
   > Read the file <路径> with the Read tool. Its first part, up to the <DECISIONS.md> tag, holds your instructions; the rest is the material to review. Do exactly what those instructions say, from that file alone: open no other file and run no commands. Your final answer must be only the JSON that the instructions ask for.

   开不了子代理时，自己按文件里的说明审一遍，并在汇报里说明“没有独立审查”。
3. **复核**，这期间不改代码：逐条对照 diff、用户的原话和 `DECISIONS.md`，查清是否属实。再自己找一遍它漏掉的，尤其是少做了什么、比以前少了什么。
4. **汇报**，放在平常的汇报里。每条都要出现，不能自己划掉：
   - **没问过你的**：排在最前。写明改了什么、你会感觉到什么、还有什么选项，请用户选，然后停下等。
   - **你要求过、做法是我选的**：每条一行。
   - **误报**：每条一行，附理由。
   - 什么都没有，就用一句话说明审过了。
5. **收尾**：汇报前运行 `python3 .claude/skills/decision-review/decision_review.py done --session <编号>`。用户选定后，照他的意思写进 `DECISIONS.md`；没有用户的话，不改这个文件。
