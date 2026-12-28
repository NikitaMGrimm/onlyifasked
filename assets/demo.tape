Output assets/demo.gif
Require onlyifasked
Set Shell "bash"
Set Width 860
Set Height 388
Set FontFamily "DejaVu Sans Mono"
Set FontSize 16
Set Padding 24
Set LineHeight 1.25
Set Theme "Dracula"
Set TypingSpeed 35ms
Set CursorBlink false

Hide
Type "cd examples/demo && export PS1='$ '"
Enter
Sleep 300ms
Type "clear"
Enter
Wait+Line /^\$$/
Show
Type "onlyifasked replay conversation.jsonl --script script.jsonl"
Sleep 500ms
Enter
Wait+Line /^\$$/
Sleep 5s
