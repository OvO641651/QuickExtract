import { useState } from 'react';
import { CircleHelp } from 'lucide-react';
import type { Mode } from './bridge';

export function GuidePage({ mode }: { mode: Mode }) {
  const [tab, setTab] = useState<'extract' | 'compress' | 'organize'>('extract');
  const extract = [
    { title: mode === 'desktop' ? '选择输入与输出目录' : '添加需要处理的文件', text: mode === 'desktop' ? '输入目录会被递归扫描；输出位置下可选择创建“解压结果”文件夹，默认不创建。按包名分目录是默认结构，也可直接输出并保留包内层级。输入和输出选同一目录时，请确认最终实际输出根目录。' : '可以选择多个文件或整个文件夹，也可以拖放文件夹。文件夹相对路径会保留；输出可选择是否创建“解压结果”文件夹，以及按压缩包名分目录或直接输出文件。' },
    { title: '设置密码与提取选项', text: '加密压缩包可输入密码；桌面版还能直接选用本机密码库。默认仅提取图片和视频，关闭此选项可提取普通文件。默认保留原始压缩包，跳过已存在文件。' },
    { title: '开始处理并查看结果', text: mode === 'desktop' ? '点击页面底部常驻操作栏中的「开始解压」，或按 Ctrl+Enter 启动。进度可实时查看、取消；若提示密码错误，请核对大小写与空格，修改密码后重试。完成的文件保存在所选输出目录。' : '点击页面底部的「开始解压」或按 Ctrl+Enter 启动上传。部分文件处理失败时仍可下载已完成结果，并在问题清单中查看失败原因。' }
  ];
  const compress = [
    { title: '添加素材并建立项目', text: mode === 'desktop' ? '从本机选择文件或文件夹，按项目单独生成或合并为共同压缩链。项目名称与输出目录在开始前校验；模板导入后需要重新绑定路径。' : '添加浏览器文件或文件夹（上传总量不得超过当前服务端 2 GiB 限制），选择按项目单独生成或合并为共同压缩链。模板导入后需要重新选取文件。' },
    { title: '规划由内到外的压缩层', text: '在多层压缩工作空间中配置 1–20 层，选 ZIP / 7z、压缩级别、归档名和包内路径。每一外层包含唯一的前层归档，可额外插入素材；右侧预览展示虚拟树。文件名可用 {project}、{layer}、{index}、{date}。' },
    { title: '设置密码、分卷并运行', text: '支持统一、按层、指定层、首层、末层或不加密；7z 可在设置密码后加密文件名。随机密码必须安全备份，结构模板绝不保存口令。分卷为最终归档字节的 .001 等物理切分，必须保留 .qesplit.json 清单，不是 ZIP 原生分卷。' },
    { title: '保存结果并重新解压', text: mode === 'desktop' ? '任务完成后在输出目录查看归档、可选中间层与分卷；解压时选择含完整分卷组的目录，按外到内逐行填入密码。' : '任务完成后逐个下载卷和清单到同一个目录；支持授权浏览器输出文件夹后逐卷保存。解压分卷请一次上传完整卷与清单；不能依赖浏览器默认下载目录自动写盘。' }
  ];
  const organize = mode === 'desktop' ? [
    { title: '选择需要整理的目录', text: '打开目录整理页，选择源目录及原地整理或目标目录。操作前先确认目录是否包含需要保留的内容。' },
    { title: '选择规则并预览', text: '选择智能整理、全部提升或仅清理空目录，按需要设置同名冲突及空目录清理。预览会列出拟移动项目和冲突。' },
    { title: '确认执行或恢复', text: '确认预览无误后才执行移动。若需撤销上一轮整理，可使用恢复上次整理并检查结果。' }
  ] : [
    { title: '添加待整理文件', text: '在网页整理页选择文件或文件夹，也可拖放目录；确认选中数量与路径。' },
    { title: '选择整理规则', text: '根据页面提示配置分类与冲突规则，先查看文件清单，避免覆盖已有文件。' },
    { title: '下载整理结果', text: '浏览器不能直接修改本地目录；网页整理完成后下载结果，在本机确认内容后再保存。' }
  ];
  return <section className="card help-card"><div className="guide-tabs" role="tablist" aria-label="使用指南分类"><button role="tab" aria-selected={tab === 'extract'} className={tab === 'extract' ? 'selected' : ''} onClick={() => setTab('extract')}>解压指南</button><button role="tab" aria-selected={tab === 'compress'} className={tab === 'compress' ? 'selected' : ''} onClick={() => setTab('compress')}>多层压缩</button><button role="tab" aria-selected={tab === 'organize'} className={tab === 'organize' ? 'selected' : ''} onClick={() => setTab('organize')}>整理指南</button></div><div role="tabpanel" aria-label={tab === 'extract' ? '解压指南' : tab === 'compress' ? '多层压缩指南' : '整理指南'}>{(tab === 'extract' ? extract : tab === 'compress' ? compress : organize).map((item, i) => <div className="help-step" key={item.title}><span className="step">0{i + 1}</span><div><h2>{item.title}</h2><p>{item.text}</p></div></div>)}</div><div className="info-strip"><CircleHelp size={18} /><span>{tab === 'extract' ? '支持 ZIP / 7z / RAR；分卷请提供完整卷组和清单；多层密码按外到内逐行填写，留空行代表该层无密码。' : tab === 'compress' ? '先规划虚拟树再开始；输出仅默认保留最外层。分卷数及字节数以完成后的实际结果为准。' : '整理前请确认文件来源及预览，避免覆盖或误删重要内容。'}</span></div></section>;
}
