-- Names that lead out of the program's folder, or name nothing, are told as the interpreter tells them.
print(pcall(require, "no.such.module"))
print(pcall(require, "/etc/hostname"))
print(pcall(require, "../programs"))
print(pcall(require, "a\\b"))
print(pcall(require, ""))
