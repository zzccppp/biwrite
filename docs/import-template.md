# 导入模板 · Import a template

[中文](#中文) · [English](#english)

## 中文

内置模板里没有你要投的会议或期刊时，把官方模板包导入 BiWrite，之后可以反复用它新建论文。下面以 AAAI 2027 为例。

### 示例：导入 AAAI 2027 官方模板

1. 打开 <https://aaai.org/authorkit27/>，浏览器会下载 `AuthorKit27.zip`。不需要解压。
2. 在 BiWrite 中点工具栏的**新建**，再点窗口底部的**导入压缩包…**，选择刚下载的文件。
3. 窗口底部出现**模板名称**和**主文件**两栏。名称改成 `AAAI 2027`。主文件是新建论文后打开和编译的那个 `.tex`，投稿用 `AnonymousSubmission2027.tex`，录用后的终稿用 `CameraReady2027.tex`。

   ![填写模板名称并选择主文件](images/zh/template-import.jpg)

4. 点**导入**。新模板出现在**我的模板**中，带蓝色边框。

   ![导入完成，新模板在「我的模板」中](images/zh/template-imported.jpg)

5. 点它的**用此模板新建…**，为论文起一个文件夹名。BiWrite 把模板复制到这个文件夹，打开主文件并编译。

投稿和终稿都要用时，把同一个压缩包导入两次，两次选不同的主文件并起不同的名称。

### 可以导入什么

* **压缩包**：`.zip`、`.rar`、`.7z`、`.tar.gz`、`.tar`、`.tar.bz2` 和 `.tar.xz`。
* **文件夹**：点**导入文件夹…**，选择解压后的模板或自己写过的论文。
* **Overleaf 项目**：在 Overleaf 中下载项目源码，得到的 `.zip` 用同样的方法导入。
* **同事导出的模板**：对方点**导出当前项目…**得到 `.zip`，你用**导入压缩包…**导入。

包里至少要有一个可以编译的示例论文，也就是同时含 `\documentclass` 和 `\begin{document}` 的 `.tex` 文件。

### 常用模板包和主文件

以下模板包都用 BiWrite 导入过，表中的主文件都能编译成 PDF。

| 模板 | 下载 | 主文件 |
| --- | --- | --- |
| AAAI 2027 | [AuthorKit27.zip](https://aaai.org/authorkit27/) | 投稿选 `AnonymousSubmission2027.tex`，终稿选 `CameraReady2027.tex` |
| ACL 系列会议 | [acl-style-files](https://github.com/acl-org/acl-style-files/archive/refs/heads/master.zip) | `acl_latex.tex` |
| CVPR | [author-kit](https://github.com/cvpr-org/author-kit/archive/refs/heads/main.zip) | 论文选 `main.tex`，审稿回复选 `rebuttal.tex` |
| NeurIPS 2025 | [Styles.zip](https://media.neurips.cc/Conferences/NeurIPS2025/Styles.zip) | `neurips_2025.tex` |
| IEEE 会议和期刊 | [IEEEtran.zip](https://mirrors.ctan.org/macros/latex/contrib/IEEEtran.zip) | 会议选 `bare_conf.tex`，期刊选 `bare_jrnl.tex` |
| Elsevier 期刊 | [elsarticle.zip](https://mirrors.ctan.org/macros/latex/contrib/elsarticle.zip) | 数字编号引用选 `elsarticle-template-num.tex`，作者年份引用选 `elsarticle-template-harv.tex` |

ICLR 2027、ICML 2027、VLDB（PVLDB 第 20 卷）、VLDBJ、IEEE TKDE 和 IEEE TII 已经内置，不需要导入。

### 导入失败时

| 提示 | 处理方法 |
| --- | --- |
| 里面没有可以编译的论文 | 包里只有 `.cls`、`.sty` 等样式文件。到会议或期刊网站下载带示例论文的模板包。 |
| 这个压缩包打不开 | 用解压软件解压，再点**导入文件夹…**。设有密码的压缩包，以及 Windows 上文件名含中文的 `.rar`，也用这个方法。 |
| 主文件不是 UTF-8 编码 | 用其他编辑器打开主文件，另存为 UTF-8，再重新导入。 |
| 文件太多 | 一个模板最多 600 个文件、80 MB。用**导入文件夹…**只选模板所在的子文件夹。 |

导入成功但编译报错时，先看主文件是否选对。选错时在**我的模板**中删除它，再导入一次。

## English

When the venue you write for is not among the built-in templates, import its official package into BiWrite and start any number of papers from it. The example is AAAI 2027.

### Example: the official AAAI 2027 template

1. Open <https://aaai.org/authorkit27/>. The browser downloads `AuthorKit27.zip`. It does not need to be unpacked.
2. In BiWrite, click **New** in the toolbar, then **Import archive…** at the bottom of the window, and choose the file.
3. **Name** and **Main file** appear at the bottom. Change the name to `AAAI 2027`. The main file is the `.tex` file a new paper opens and compiles. Choose `AnonymousSubmission2027.tex` for a submission and `CameraReady2027.tex` for the final version.

   ![The name of the template and its main file](images/en/template-import.jpg)

4. Click **Import**. The new template is under **My templates**, with a blue border.

   ![The new template under My templates](images/en/template-imported.jpg)

5. Click its **New paper…** and name the folder of the paper. BiWrite copies the template there, opens the main file and compiles it.

To have both the submission and the final version, import the same archive twice, each time with another main file and name.

### What can be imported

* **Archives**: `.zip`, `.rar`, `.7z`, `.tar.gz`, `.tar`, `.tar.bz2` and `.tar.xz`.
* **Folders**: **Import folder…** takes an unpacked template or a paper of your own.
* **Overleaf projects**: download the source of the project from Overleaf and import the `.zip` the same way.
* **A colleague's template**: **Export this project…** gives a `.zip` for **Import archive…**.

The package needs at least one sample paper that compiles, that is a `.tex` file with both `\documentclass` and `\begin{document}`.

### Common packages and their main files

Each of these packages was imported with BiWrite, and the main files in the table compile to a PDF.

| Template | Download | Main file |
| --- | --- | --- |
| AAAI 2027 | [AuthorKit27.zip](https://aaai.org/authorkit27/) | `AnonymousSubmission2027.tex` for a submission, `CameraReady2027.tex` for the final version |
| ACL conferences | [acl-style-files](https://github.com/acl-org/acl-style-files/archive/refs/heads/master.zip) | `acl_latex.tex` |
| CVPR | [author-kit](https://github.com/cvpr-org/author-kit/archive/refs/heads/main.zip) | `main.tex` for the paper, `rebuttal.tex` for the rebuttal |
| NeurIPS 2025 | [Styles.zip](https://media.neurips.cc/Conferences/NeurIPS2025/Styles.zip) | `neurips_2025.tex` |
| IEEE conferences and journals | [IEEEtran.zip](https://mirrors.ctan.org/macros/latex/contrib/IEEEtran.zip) | `bare_conf.tex` for a conference, `bare_jrnl.tex` for a journal |
| Elsevier journals | [elsarticle.zip](https://mirrors.ctan.org/macros/latex/contrib/elsarticle.zip) | `elsarticle-template-num.tex` for numbered citations, `elsarticle-template-harv.tex` for author and year |

ICLR 2027, ICML 2027, VLDB (PVLDB volume 20), VLDBJ, IEEE TKDE and IEEE TII are built in and need no import.

### When an import fails

| Message | What to do |
| --- | --- |
| There is no paper in it to compile | The package holds only style files such as `.cls` and `.sty`. Download the one with a sample paper from the site of the venue. |
| This archive cannot be opened | Unpack it with another program, then use **Import folder…**. The same goes for an archive with a password and, on Windows, for a `.rar` with Chinese file names. |
| The main file is not UTF-8 text | Open it in another editor, save it as UTF-8 and import again. |
| It holds too many files | A template can have up to 600 files and 80 MB. Use **Import folder…** on the subfolder of the template. |

When a template was imported but does not compile, check its main file first. If it is the wrong one, delete the template under **My templates** and import it again.
